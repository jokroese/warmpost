#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$REPO_ROOT/receiver"

: "${WARMPOST_FIRMWARE_VERSION:?Set the candidate version (max 31 ASCII characters)}"
: "${WARMPOST_FIRMWARE_BUILD:=$(git -C "$REPO_ROOT" rev-parse HEAD)}"
: "${WARMPOST_FIRMWARE_PUBLIC_KEY:=$(tr -d '\r\n' < firmware-public-key.hex 2>/dev/null || true)}"
: "${WARMPOST_FIRMWARE_PUBLIC_KEY:?Set the 64-character lowercase Ed25519 public key hex or provide receiver/firmware-public-key.hex}"
: "${SOURCE_DATE_EPOCH:=$(git -C "$REPO_ROOT" show -s --format=%ct HEAD)}"
export WARMPOST_FIRMWARE_VERSION WARMPOST_FIRMWARE_BUILD WARMPOST_FIRMWARE_PUBLIC_KEY SOURCE_DATE_EPOCH

FEATURES=device
case "${WARMPOST_RECOVERY_TEST:-}" in
  "") ;;
  stall) FEATURES=device,watchdog-recovery-test ;;
  panic) FEATURES=device,panic-recovery-test ;;
  *) echo 'WARMPOST_RECOVERY_TEST must be stall or panic' >&2; exit 1 ;;
esac
if [[ "$FEATURES" != device && "$WARMPOST_FIRMWARE_VERSION" != *-test* ]]; then
  echo 'Recovery test firmware must have -test in its version' >&2
  exit 1
fi

cargo +esp build --locked --release -Z build-std=core,alloc \
  --target xtensa-esp32s3-none-elf --features "$FEATURES"

idf.py -C bootloader -B target/bootloader build

mkdir -p target/candidate
APP="target/xtensa-esp32s3-none-elf/release/warmpost-receiver"
cp "$APP" target/candidate/firmware.elf
printf 'build=%s\nversion=%s\nfeatures=%s\n' \
  "$WARMPOST_FIRMWARE_BUILD" "$WARMPOST_FIRMWARE_VERSION" "$FEATURES" \
  > target/candidate/build.txt
espflash save-image --chip esp32s3 --flash-size 4mb \
  --partition-table partitions.csv --target-app-partition ota_0 \
  "$APP" target/candidate/firmware.bin
espflash save-image --chip esp32s3 --flash-size 4mb \
  --partition-table partitions.csv --target-app-partition ota_0 \
  "$APP" target/candidate/initial-app.bin
cp target/bootloader/bootloader/bootloader.bin target/candidate/bootloader.bin
espflash partition-table --to-binary partitions.csv \
  --output target/candidate/partitions.bin
printf '%s\n' "Unsigned candidate bundle is in receiver/target/candidate"
