#!/usr/bin/env python3
"""Replay saved local regressions against archived baseline or current targets."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import time

ROOT = Path(__file__).resolve().parent


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--label", required=True, choices=["baseline", "fixed"])
    args = parser.parse_args()
    output = ROOT / "runs" / ("replay-" + args.label)
    output.mkdir(parents=True, exist_ok=False)
    results = []
    for path in sorted((ROOT / "regressions").iterdir()):
        target = "weather_state" if path.name.startswith("weather-") else "aurora_grid"
        binary = (ROOT / "runs" / "baseline" / target / target if args.label == "baseline" else
                  ROOT / "target" / "x86_64-unknown-linux-gnu" / "release" / target)
        command = [str(binary), str(path), "-runs=1", "-timeout=3", "-rss_limit_mb=768",
                   "-seed=424242", f"-artifact_prefix={output}/"]
        environment = os.environ.copy()
        environment["RUST_BACKTRACE"] = "1"
        environment["ASAN_OPTIONS"] = "detect_leaks=1:abort_on_error=1:symbolize=1"
        start = time.monotonic()
        with (output / (path.name + ".log")).open("w") as log:
            process = subprocess.run(command, stdout=log, stderr=subprocess.STDOUT,
                                     env=environment, timeout=12)
        result = {"input": path.name, "exit_code": process.returncode,
                  "wall_seconds": round(time.monotonic() - start, 3)}
        results.append(result)
        print(json.dumps(result), flush=True)
    (output / "summary.json").write_text(json.dumps(results, indent=2) + "\n")
    # The zero-width case hangs in debug builds, but the optimized baseline
    # binary returns successfully; keep it as a non-crashing edge case.
    if any((item["exit_code"] == 0) !=
           (args.label == "fixed" or item["input"] == "aurora-zero-width.bin")
           for item in results):
        raise SystemExit("unexpected regression outcome; inspect replay logs")


if __name__ == "__main__":
    main()
