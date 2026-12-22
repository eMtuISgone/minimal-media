"""Measure only the viewer process. Run from the repository root after a release build."""
import argparse
from collections import Counter
import csv
import ctypes as c
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import tempfile
import time


def drm_counters(files):
    # One DRM client may be visible through several duplicated file descriptors.
    counters = {}
    for path in files:
        try:
            text = path.read_text()
        except OSError:
            continue
        client = re.search(r"drm-client-id:\s*(\d+)", text)
        if not client:
            continue
        device = re.search(r"drm-pdev:\s*(\S+)", text)
        for engine, ns in re.findall(r"^drm-engine-([\w-]+):\s*(\d+) ns", text, re.M):
            key = (device[1] if device else "", client[1], engine)
            counters[key] = int(ns)
    return counters


def engine_usage(start, end, elapsed):
    usage = {}
    for key in start.keys() & end.keys():
        delta = end[key] - start[key]
        if delta >= 0:
            name = key[-1]
            usage[name] = usage.get(name, 0) + delta / 1e7 / elapsed
    return {k: round(v, 2) for k, v in sorted(usage.items())}


def linux_sample(pid):
    proc = Path("/proc") / str(pid)
    stat = (proc / "stat").read_text().rsplit(")", 1)[1].split()
    cpu = (int(stat[11]) + int(stat[12])) / os.sysconf("SC_CLK_TCK")
    rss = int(stat[21]) * os.sysconf("SC_PAGE_SIZE")
    return cpu, rss, drm_counters((proc / "fdinfo").iterdir())


def windows_sample(pid):
    # PROCESS_MEMORY_COUNTERS has two DWORDs followed by eight SIZE_T fields.
    class Counters(c.Structure):
        _fields_ = [("size", c.c_uint32), ("faults", c.c_uint32),
                    ("peak", c.c_size_t), ("rss", c.c_size_t), ("rest", c.c_size_t * 6)]

    kernel = c.windll.kernel32
    kernel.OpenProcess.restype = c.c_void_p
    handle = c.c_void_p(kernel.OpenProcess(0x0410, False, pid))
    if not handle:
        raise c.WinError()
    try:
        times = [c.c_ulonglong() for _ in range(4)]
        mem = Counters()
        mem.size = c.sizeof(mem)
        if not kernel.GetProcessTimes(handle, *(c.byref(t) for t in times)):
            raise c.WinError()
        if not c.windll.psapi.GetProcessMemoryInfo(handle, c.byref(mem), mem.size):
            raise c.WinError()
        return (times[2].value + times[3].value) / 1e7, mem.rss, {}
    finally:
        kernel.CloseHandle(handle)


def windows_engines(output, pid):
    rows = csv.reader(output.splitlines())
    headers = next(rows, [])
    samples = []
    for row in rows:
        engines = {}
        for name, value in zip(headers, row):
            match = re.search(rf"\(pid_{pid}_.*?_engtype_([^)]+)\)", name, re.I)
            if match:
                try:
                    pct = float(value.replace(",", "."))
                except ValueError:
                    continue
                engines[match[1]] = engines.get(match[1], 0) + pct
        if engines:
            samples.append(engines)
    return {k: round(statistics.mean(s[k] for s in samples if k in s), 2)
            for k in sorted({k for s in samples for k in s})}


def sample(player, folder, seconds):
    read = windows_sample if os.name == "nt" else linux_sample
    meter = None
    with (folder / "gpu.csv").open("wb") as gpu:
        if os.name == "nt":
            try:
                meter = subprocess.Popen(["typeperf", r"\GPU Engine(*)\Utilization Percentage",
                                          "-sc", str(seconds)], stdout=gpu, stderr=subprocess.DEVNULL)
            except FileNotFoundError:
                pass
        try:
            start = time.monotonic()
            cpu0, rss, engines0 = read(player.pid)
            samples = [rss]
            while time.monotonic() - start < seconds:
                time.sleep(0.2)
                if player.poll() is not None:
                    raise RuntimeError("Viewer closed during measurement")
                cpu, rss, engines = read(player.pid)
                samples.append(rss)
            elapsed = time.monotonic() - start
        finally:
            if meter is not None:
                try:
                    meter.wait(timeout=1)
                except subprocess.TimeoutExpired:
                    meter.kill()
                    meter.wait()
    usage = engine_usage(engines0, engines, elapsed)
    if meter is not None and meter.returncode == 0:
        usage = windows_engines((folder / "gpu.csv").read_text(errors="replace"), player.pid)
    return dict(cpu_pct=round((cpu - cpu0) * 100 / elapsed, 2),
                rss_mib=round(statistics.mean(samples) / 2**20, 2),
                gpu_engine_pct=usage or None, seconds=round(elapsed, 3))


def caps(log):
    result = {}
    for line in re.sub(r"\x1b\[[0-9;]*m", "", log).splitlines():
        if "Negotiated video caps" in line:
            fields = dict(re.findall(r'(\w+)="?([^"\s]+)', line))
            result[fields.pop("pad")] = fields
    return result


def texture_path(trace):
    builders = Counter(re.findall(r"Created frame using (\w+TextureBuilder)", trace))
    if not builders:
        return None
    return dict(builders=dict(builders), noncontiguous_copies=trace.count("Buffer is not contiguous, copying"))


def run(args, mode, folder, *, diagnose=False):
    output = folder / "viewer.log"
    trace = folder / "frames.log"
    env = dict(os.environ, MINIMAL_MEDIA_VIDEO_CAPS="1", MINIMAL_MEDIA_PLAYBIN="playbin",
               MINIMAL_MEDIA_FORCE_SW_DECODERS=str(int(mode == "software")),
               GST_REGISTRY_1_0=str(folder / (mode + ".bin")), GST_DEBUG_NO_COLOR="1")
    # Keep per-frame tracing out of timed samples. The diagnostic run also warms the registry.
    env.update(GST_DEBUG="gtk4paintablesink:5,basesink:5" if diagnose else "0",
               GST_DEBUG_FILE=str(trace))
    if mode == "alternate":
        env["GST_PLUGIN_PATH_1_0"] = str(args.alternate.resolve())
    with output.open("wb") as log:
        started = time.monotonic()
        player = subprocess.Popen([args.viewer.resolve(), args.video.resolve()], env=env,
                                  stdout=log, stderr=log)
        try:
            def read():
                text = output.read_text(errors="replace")
                if player.poll() is not None or "GStreamer playback error" in text:
                    raise RuntimeError(text[-2000:])
                return text

            while "sink" not in (path := caps(read())):
                if time.monotonic() - started > 30:
                    raise RuntimeError("No GTK caps: " + read()[-2000:])
                time.sleep(0.02)
            ready = round((time.monotonic() - started) * 1000)
            time.sleep(1)
            result = {} if diagnose else sample(player, folder, 5)
            text = read()
            if "reached end of stream" in text or caps(text) != path:
                raise RuntimeError("Use a video longer than 7 seconds with stable caps")
            if args.eos:
                deadline = time.monotonic() + 10
                while "reached end of stream" not in read():
                    if time.monotonic() > deadline:
                        raise RuntimeError("Fixture did not finish")
                    time.sleep(0.1)
        finally:
            if player.poll() is None:
                player.terminate()
                try:
                    player.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    player.kill()
                    player.wait()
    if diagnose:
        debug = trace.read_text(errors="replace") if trace.exists() else ""
        result["texture_path"] = texture_path(debug)
        if args.eos:
            frames = re.search(r"gtk4paintablesink\d+> rendered: (\d+), dropped: (\d+)", debug)
            if not frames or not int(frames[1]):
                raise RuntimeError("No rendered frames")
            result.update(rendered=int(frames[1]), dropped=int(frames[2]))
    if "src" not in path:
        raise RuntimeError("Missing decoder output caps")
    return dict(mode=mode, caps_ms=ready, **path, **result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("video", type=Path)
    binary = "mm.exe" if os.name == "nt" else "mm"
    parser.add_argument("--viewer", type=Path, default=Path("target/release") / binary)
    parser.add_argument("--alternate", type=Path, help="Compare this GTK plugin directory instead of forcing SW")
    parser.add_argument("--eos", action="store_true", help="Wait for the eight-second CI clip and check frames")
    args = parser.parse_args()
    if not args.video.is_file() or not args.viewer.is_file():
        parser.error("Video and mm release binary must exist")
    other = "alternate" if args.alternate else "software"
    diagnostics = {}
    results = []
    with tempfile.TemporaryDirectory() as tmp:
        for mode in ("auto", other):
            diagnostics[mode] = run(args, mode, Path(tmp), diagnose=True)
            print("Diagnostic", json.dumps(diagnostics[mode]), flush=True)
        for mode in ["auto", other, other, "auto"] * 2:
            result = run(args, mode, Path(tmp))
            if any(result[k] != diagnostics[mode][k] for k in ("src", "sink")):
                raise RuntimeError(f"Video path changed during {mode} runs")
            print(json.dumps(result), flush=True)
            results.append(result)

    report = Path("target/playback-report.json")
    report.parent.mkdir(exist_ok=True)
    report.write_text(json.dumps(dict(diagnostics=diagnostics, samples=results), indent=2) + "\n")
    for mode in ("auto", other):
        group = [r for r in results if r["mode"] == mode]
        engines = [r["gpu_engine_pct"] or {} for r in group]
        gpu = {key: round(statistics.median(s[key] for s in engines), 2)
               for key in sorted(set.intersection(*(set(s) for s in engines)))}
        print(mode, "median", dict(cpu_pct=round(statistics.median(r["cpu_pct"] for r in group), 2),
                                   rss_mib=round(statistics.median(r["rss_mib"] for r in group), 2),
                                   gpu_engine_pct=gpu or None))
    if args.alternate and results[1]["sink"]["format"] not in ("I420", "NV12"):
        raise RuntimeError("Alternate GTK sink did not negotiate YUV")


if __name__ == "__main__":
    main()
