"""Use Thermal Lab as an external CLI."""

import json
import subprocess
from pathlib import Path


class Printer:
    def __init__(self, lab_root: Path | None, alias: str, data: Path):
        self.lab_root, self.alias, self.data = lab_root, alias, data

    @property
    def configured(self):
        return bool(self.lab_root and (self.lab_root / ".venv/bin/thermal-lab").is_file())

    def send(self, job) -> tuple[str, str]:
        assert self.lab_root is not None
        directory = self.data / "attempts" / job["id"]
        # Existing evidence is never overwritten or replayed.
        directory.mkdir(parents=True, exist_ok=False)
        (directory / "post.png").write_bytes(job["png"])
        cli = str(self.lab_root / ".venv/bin/thermal-lab")
        commands = [
            [
                cli,
                "prepare",
                str(directory / "post.png"),
                "--printer",
                self.alias,
                "--output",
                str(directory / "prepared"),
                "--json",
            ],
            [
                cli,
                "print",
                "--job",
                str(directory / "prepared"),
                "--printer",
                self.alias,
                "--record",
                str(directory / "printer-run"),
                "--yes",
                "--json",
            ],
        ]
        for stage, command in zip(("prepare", "print"), commands):
            # Files keep output bounded in RAM and preserve diagnostics across interruption.
            with (
                (directory / f"{stage}.stdout").open("wb") as out,
                (directory / f"{stage}.stderr").open("wb") as err,
            ):
                try:
                    result = subprocess.run(
                        command, cwd=self.lab_root, stdout=out, stderr=err, timeout=240, check=False
                    )
                except subprocess.TimeoutExpired:
                    return (
                        "uncertain",
                        "The printer took too long. Check the paper; no automatic retry.",
                    )
            if result.returncode:
                return (
                    "failed" if stage == "prepare" else "uncertain",
                    "Preparation failed; no print sent."
                    if stage == "prepare"
                    else "The printer did not confirm the attempt. Check the paper; no automatic retry.",
                )
        result = json.loads((directory / "printer-run/result.json").read_text())
        if result.get("outcome") != "sent":
            return "uncertain", "Check the paper. The result is uncertain and will not retry."
        return "sent", "Sent to the printer. Physical output has not been verified."
