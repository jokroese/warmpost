#!/usr/bin/env python3
"""Sign and stage Warmpost ESP32-S3 OTA releases."""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import re
import struct
import sys
import urllib.error
import urllib.request
from pathlib import Path

MAX_IMAGE_SIZE = 0x180000
MIN_IMAGE_SIZE = 304
MAX_ENVELOPE_SIZE = 1024
VERSION_RE = re.compile(r"^[A-Za-z0-9._+-]{1,31}$", re.ASCII)
BUILD_RE = re.compile(r"^[0-9a-f]{40}$", re.ASCII)
SHA_RE = re.compile(r"^[0-9a-f]{64}$", re.ASCII)


def compact_json(value: object) -> bytes:
    return json.dumps(value, separators=(",", ":"), ensure_ascii=True).encode("ascii")


def read_manifest(path: Path) -> tuple[dict, bytes, bytes]:
    envelope_bytes = path.read_bytes()
    if len(envelope_bytes) > MAX_ENVELOPE_SIZE:
        raise ValueError(f"signed envelope exceeds {MAX_ENVELOPE_SIZE} bytes")
    envelope = json.loads(envelope_bytes)
    if set(envelope) != {"manifest", "signature"}:
        raise ValueError("envelope must contain only manifest and signature")
    manifest_bytes = base64.urlsafe_b64decode(envelope["manifest"] + "=" * (-len(envelope["manifest"]) % 4))
    manifest = json.loads(manifest_bytes)
    if compact_json(manifest) != manifest_bytes:
        raise ValueError("manifest bytes are not compact canonical JSON")
    expected = {"build", "kind", "schema", "sequence", "sha256", "size", "target", "url", "version"}
    if set(manifest) != expected:
        raise ValueError("manifest contains missing or unknown fields")
    if manifest["schema"] != 1 or manifest["target"] != "esp32s3" or manifest["kind"] != "esp-app":
        raise ValueError("manifest schema, target, or kind is unsupported")
    if type(manifest["sequence"]) is not int or not 1 <= manifest["sequence"] <= 0xFFFFFFFF:
        raise ValueError("manifest sequence must be in the range 1..4294967295")
    if type(manifest["size"]) is not int or not MIN_IMAGE_SIZE <= manifest["size"] <= MAX_IMAGE_SIZE:
        raise ValueError("manifest image size is outside the supported range")
    if not isinstance(manifest["version"], str) or not VERSION_RE.fullmatch(manifest["version"]):
        raise ValueError("manifest version is invalid")
    if not isinstance(manifest["build"], str) or not BUILD_RE.fullmatch(manifest["build"]):
        raise ValueError("manifest build identifier is invalid")
    if not isinstance(manifest["sha256"], str) or not SHA_RE.fullmatch(manifest["sha256"]):
        raise ValueError("manifest image digest is invalid")
    if manifest["url"] != f"/api/device/firmware/images/{manifest['sha256']}":
        raise ValueError("manifest image URL does not match its digest")
    signature = bytes.fromhex(envelope["signature"])
    if len(signature) != 64 or envelope["signature"] != envelope["signature"].lower():
        raise ValueError("signature must be 64 bytes encoded as lowercase hex")
    return manifest, manifest_bytes, signature


def sign(args: argparse.Namespace) -> None:
    try:
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    except ImportError as exc:
        raise ValueError("install Python package cryptography to sign releases") from exc

    image = args.image.read_bytes()
    if not MIN_IMAGE_SIZE <= len(image) <= MAX_IMAGE_SIZE:
        raise ValueError(f"application image must be {MIN_IMAGE_SIZE}..{MAX_IMAGE_SIZE} bytes")
    if not VERSION_RE.fullmatch(args.version):
        raise ValueError("version must be 1–31 ASCII letters, digits, dot, underscore, plus, or hyphen")
    if not BUILD_RE.fullmatch(args.build):
        raise ValueError("build must be a lowercase 40-character git commit SHA")
    if not 1 <= args.sequence <= 0xFFFFFFFF:
        raise ValueError("sequence must be in the range 1..4294967295")

    digest = hashlib.sha256(image).hexdigest()
    manifest = {
        "build": args.build,
        "kind": "esp-app",
        "schema": 1,
        "sequence": args.sequence,
        "sha256": digest,
        "size": len(image),
        "target": "esp32s3",
        "url": f"/api/device/firmware/images/{digest}",
        "version": args.version,
    }
    manifest_bytes = compact_json(manifest)
    key_data = args.private_key.read_bytes()
    key = serialization.load_pem_private_key(key_data, password=None)
    if not isinstance(key, Ed25519PrivateKey):
        raise ValueError("private key must be an Ed25519 PEM key")
    expected_public_key = args.public_key.read_text(encoding="ascii").strip()
    actual_public_key = key.public_key().public_bytes(
        encoding=serialization.Encoding.Raw,
        format=serialization.PublicFormat.Raw,
    ).hex()
    if not re.fullmatch(r"[0-9a-f]{64}", expected_public_key) or actual_public_key != expected_public_key:
        raise ValueError("signing key does not match the configured firmware public key")
    signature = key.sign(manifest_bytes)
    envelope = {
        "manifest": base64.urlsafe_b64encode(manifest_bytes).rstrip(b"=").decode("ascii"),
        "signature": signature.hex(),
    }
    envelope_bytes = compact_json(envelope)
    if len(envelope_bytes) > MAX_ENVELOPE_SIZE:
        raise ValueError(f"signed envelope exceeds {MAX_ENVELOPE_SIZE} bytes")
    args.output.mkdir(parents=True, exist_ok=True)
    (args.output / "manifest.json").write_bytes(envelope_bytes + b"\n")
    (args.output / "firmware.bin").write_bytes(image)
    print(f"Signed sequence {args.sequence}: {args.version} ({len(image)} bytes, SHA-256 {digest})")


def request(url: str, method: str, body: bytes | None = None, token: str | None = None) -> None:
    headers = {"User-Agent": "Warmpost-OTA/1"}
    if body is not None:
        headers["Content-Type"] = "application/octet-stream"
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, data=body, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=60) as response:
            if response.status != 204:
                raise ValueError(f"unexpected response: HTTP {response.status}")
    except urllib.error.HTTPError as exc:
        detail = exc.read(512).decode("utf-8", errors="replace")
        raise ValueError(f"{method} {url} failed: HTTP {exc.code}: {detail}") from exc


def operator_token() -> str:
    token = os.environ.get("WARMPOST_OTA_OPERATOR_TOKEN", "")
    if not re.fullmatch(r"wp_ota_[0-9a-f]{64}", token, re.ASCII):
        raise ValueError("set WARMPOST_OTA_OPERATOR_TOKEN to the configured wp_ota_ credential")
    return token


def upload(args: argparse.Namespace) -> None:
    manifest, _, _ = read_manifest(args.manifest)
    image = args.image.read_bytes()
    digest = hashlib.sha256(image).hexdigest()
    if len(image) != manifest["size"] or digest != manifest["sha256"]:
        raise ValueError("image size or SHA-256 does not match signed manifest")
    envelope = args.manifest.read_bytes().rstrip(b"\r\n")
    payload = struct.pack(">I", len(envelope)) + envelope + image
    base = args.base_url.rstrip("/")
    request(f"{base}/api/operator/firmware/releases", "PUT", payload, operator_token())
    print(f"Staged signed sequence {manifest['sequence']} ({manifest['version']}); it is not active yet")


def activate(args: argparse.Namespace) -> None:
    token = operator_token()
    request(f"{args.base_url.rstrip('/')}/api/operator/firmware/active/{args.sequence}", "PUT", token=token)
    print(f"Activated firmware sequence {args.sequence}")


def withdraw(args: argparse.Namespace) -> None:
    request(f"{args.base_url.rstrip('/')}/api/operator/firmware/active", "DELETE", token=operator_token())
    print("Withdrew active firmware release")


def parser() -> argparse.ArgumentParser:
    root = argparse.ArgumentParser(description=__doc__)
    commands = root.add_subparsers(required=True)
    p = commands.add_parser("sign", help="sign an unsigned application image locally")
    p.add_argument("--image", type=Path, required=True)
    p.add_argument("--sequence", type=int, required=True)
    p.add_argument("--version", required=True)
    p.add_argument("--build", required=True)
    p.add_argument("--private-key", type=Path, required=True)
    p.add_argument("--public-key", type=Path, required=True, help="embedded raw-hex firmware public key")
    p.add_argument("--output", type=Path, required=True)
    p.set_defaults(run=sign)
    p = commands.add_parser("upload", help="upload a signed release as an inactive candidate")
    p.add_argument("--base-url", required=True)
    p.add_argument("--manifest", type=Path, required=True)
    p.add_argument("--image", type=Path, required=True)
    p.set_defaults(run=upload)
    p = commands.add_parser("activate", help="activate a previously staged sequence")
    p.add_argument("--base-url", required=True)
    p.add_argument("--sequence", type=int, required=True)
    p.set_defaults(run=activate)
    p = commands.add_parser("withdraw", help="withdraw the currently active release")
    p.add_argument("--base-url", required=True)
    p.set_defaults(run=withdraw)
    return root


def main() -> int:
    args = parser().parse_args()
    try:
        args.run(args)
    except (OSError, ValueError, KeyError, TypeError, json.JSONDecodeError) as exc:
        print(f"ota-release: {exc}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
