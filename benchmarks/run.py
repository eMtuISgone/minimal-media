"""Compare runtime dispatch and global AVX2 code generation, with and without separate PGO training."""
from collections import defaultdict
from pathlib import Path
from statistics import median
import os
import platform
import shutil
import subprocess
import tempfile

def output(*args):
    return subprocess.check_output(args, text=True).strip()

def run(*args, **options):
    subprocess.run(args, check=True, **options)

report = Path("target/pixel-report")
report.mkdir(parents=True, exist_ok=True)
version = output("rustc", "-vV")
host = next(line.split()[1] for line in version.splitlines() if line.startswith("host:"))
suffix = ".exe" if os.name == "nt" else ""
tools = Path(output("rustc", "--print", "sysroot")) / "lib/rustlib" / host / "bin"
cpu = platform.processor() if suffix else next(line.split(":")[1].strip() for line in
                                              Path("/proc/cpuinfo").read_text().splitlines()
                                              if line.startswith("model name"))
metadata = f"{output('git', 'rev-parse', 'HEAD')}\n{platform.platform()}\n{cpu}\n{version}\n"
print(metadata, flush=True)
(report / "environment.txt").write_text(metadata)
flags = ["rustc", "--edition=2021", "benchmarks/pixels.rs", "-Copt-level=3",
         "-Clto=fat", "-Ccodegen-units=1", "-Cstrip=symbols"]
samples = defaultdict(list)
hashes = {}
names = ["baseline", "avx2", "pgo", "avx2-pgo"]

def measure(name, round_id):
    lines = output(work / (name + suffix)).splitlines()
    checks = [line for line in lines if line.startswith("hash,")]
    if len(checks) != 8 or checks != hashes.setdefault("reference", checks):
        raise RuntimeError(f"Pixel mismatch in {name}")
    for line in lines:
        if line.startswith("hash,"):
            continue
        size, case, iteration, nanos = line.split(",")
        samples[size, case, name].append(int(nanos) / 1e6)
        raw.write(f"{round_id},{name},{line}\n")

with tempfile.TemporaryDirectory() as directory, (report / "samples.csv").open("w") as raw:
    work = Path(directory)
    raw.write("round,variant,size,case,iteration,ns\n")
    for name in names:
        print("Building", name, flush=True)
        cmd = flags + (["-Ctarget-feature=+avx2"] if name.startswith("avx2") else [])
        if name.endswith("pgo"):
            profiles = work / (name + "-raw")
            profiles.mkdir()
            train = work / ("train" + suffix)
            run(*cmd, f"-Cprofile-generate={profiles}", "-o", train)
            run(train, "train", stdout=subprocess.DEVNULL)
            data = work / (name + ".profdata")
            run(tools / ("llvm-profdata" + suffix), "merge", "-o", data, profiles)
            cmd += [f"-Cprofile-use={data}"]
        binary = work / (name + suffix)
        run(*cmd, "--emit=link,asm", "--out-dir", work)
        (work / ("pixels" + suffix)).replace(binary)
        assembly = report / (name + ".s")
        shutil.copyfile(work / "pixels.s", assembly)
        # Diagnostic only. Static counts cover the driver and standard library too.
        lines = assembly.read_text(errors="replace").splitlines()
        ops = ("pshufb", "pmullw", "pmulhuw", "punpcklbw")
        for op in ops:
            matches = [line for line in lines if op in line]
            print(name, op, len(matches), "YMM", sum("ymm" in line for line in matches))
        for i, line in enumerate(lines):
            if "pmullw" in line and "ymm" in line:
                print("vector loop", name, " ".join(x.strip() for x in lines[i-3:i+7]))
                break
        if name == "baseline":
            measure(name, "pilot")
            print("Pilot ms", {k: round(median(v), 2) for k, v in samples.items()}, flush=True)
            samples.clear()
    # Balanced order. Each build occupies every position once.
    for i, order in enumerate(["0132", "1203", "2310", "3021"]):
        for index in order:
            measure(names[int(index)], i)

rows = ["## Pixel conversion timings", f"{cpu} · {host} · median of 12 samples in ms",
        "Negative percentages mean less elapsed time relative to baseline.",
        "", "| Size | Operation | Runtime | Global AVX2 | Runtime + PGO | Global AVX2 + PGO |",
        "|---|---|---:|---:|---:|---:|"]
for size, case, variant in samples:
    if variant != "baseline":
        continue
    values = [median(samples[size, case, n]) for n in names]
    cells = [f"{v:.2f} ({(v / values[0] - 1):+.1%})" for v in values[1:]]
    rows.append(f"| {size} | {case} | {values[0]:.2f} | " + " | ".join(cells) + " |")
summary = "\n".join(rows) + "\n"
print(summary)
(report / "summary.md").write_text(summary)
(report / "checks.txt").write_text("\n".join(hashes["reference"]))
if "GITHUB_STEP_SUMMARY" in os.environ:
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf8") as out:
        out.write(summary)
