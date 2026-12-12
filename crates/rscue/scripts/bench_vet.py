"""Linux CLI benchmark. Pass one or more release binaries to compare."""
import os
from pathlib import Path
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import perf_counter


def measure(binary, cwd, flags):
    start = perf_counter()
    with subprocess.Popen([binary, "vet", *flags, "schema.cue", "data.jsonl"], cwd=cwd) as process:
        _, status, usage = os.wait4(process.pid, 0)
        process.returncode = os.waitstatus_to_exitcode(status)
        if process.returncode:
            raise SystemExit(f"{binary} failed with status {process.returncode}")
    return (perf_counter() - start) * 1000, usage.ru_maxrss / 1024


if len(sys.argv) < 2:
    raise SystemExit("usage: python3 scripts/bench_vet.py target/release/rscue [other-binary ...]")

with TemporaryDirectory() as tmp:
    root = Path(tmp)
    binaries = [Path(arg).resolve() for arg in sys.argv[1:]]
    for flags in ([], ["-d", "#Row"]):
        schema = "{name: string, age: int & >=0}"
        (root / "schema.cue").write_text(("#Row: " if flags else "") + schema + "\n")
        for count in (1000, 10000):
            (root / "data.jsonl").write_text('{"name":"Alice","age":30}\n' * count)
            runs = {binary: [] for binary in binaries}
            for _ in range(5):
                for binary in binaries:
                    runs[binary].append(measure(binary, root, flags))
            for binary, results in runs.items():
                times, peaks = zip(*results)
                print(binary, flags, count, f"{median(times):.1f} ms, {median(peaks):.1f} MiB peak RSS", flush=True)
