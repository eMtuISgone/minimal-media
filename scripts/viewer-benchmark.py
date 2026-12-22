"""Linux CI only. Run inside a dedicated Xvfb display without a window manager."""
import ctypes as c
from contextlib import contextmanager
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile
from time import monotonic, sleep


def bind(lib, name, result, *args):
    fn = getattr(lib, name)
    fn.argtypes = args
    fn.restype = result
    return fn


# Xvfb uses a 24-bit TrueColor root. Observe the actual composited pixels
# without instrumenting GTK, the decoder, or the viewer's main loop.
ptr, word, integer = c.c_void_p, c.c_ulong, c.c_int
x = c.CDLL("libX11.so.6")
display = bind(x, "XOpenDisplay", ptr, c.c_char_p)(None)
if not display:
    raise RuntimeError("Start a private Xvfb server")
root = bind(x, "XDefaultRootWindow", word, ptr)(display)
get_image = bind(x, "XGetImage", ptr, ptr, word, integer, integer, c.c_uint, c.c_uint, word, integer)
get_pixel = bind(x, "XGetPixel", word, ptr, integer, integer)
destroy = bind(x, "XDestroyImage", integer, ptr)
keycode = bind(x, "XKeysymToKeycode", c.c_ubyte, ptr, word)
fake_key = bind(c.CDLL("libXtst.so.6"), "XTestFakeKeyEvent", integer, ptr, c.c_uint, integer, word)
flush = bind(x, "XFlush", integer, ptr)


def key(symbol):
    code = keycode(display, symbol)
    for pressed in (1, 0):
        if not code or not fake_key(display, code, pressed, 0):
            raise RuntimeError("XTest input failed")
    flush(display)


def pixel():
    image = get_image(display, root, 450, 280, 1, 1, 0xffffff, 2)
    if not image:
        raise RuntimeError("XGetImage failed")
    value = get_pixel(image, 0, 0)
    destroy(image)
    return value


def wait_for(proc, predicate):
    start = monotonic()
    while True:
        value = pixel()
        if proc.poll() is not None or monotonic() - start > 10:
            raise RuntimeError(f"Missing frame, exit={proc.poll()}, pixel={value:06x}")
        if predicate(value):
            return
        sleep(.002)


def visible(proc, index):
    # Hue inversion flips the green middle bar to magenta on odd files.
    def matches(value):
        red, green, blue = value >> 16, (value >> 8) & 255, value & 255
        return (green - max(red, blue) > 65 if index % 2 == 0
                else min(red, blue) - green > 65)
    wait_for(proc, matches)


@contextmanager
def launch(path):
    if pixel() != 0:
        raise RuntimeError("Expected an empty Xvfb display")
    start = monotonic()
    with subprocess.Popen(["target/release/mm", path]) as proc:
        try:
            yield proc, start
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
    sleep(.15)


def memory(pid):
    fields = Path(f"/proc/{pid}/status").read_text().splitlines()
    return {s.split(":")[0]: round(int(s.split()[1]) / 1024, 2)
            for s in fields if s.startswith(("VmRSS:", "VmHWM:"))}


def idle(proc):
    def ticks():
        stat = Path(f"/proc/{proc.pid}/stat").read_text().rsplit(")", 1)[1].split()
        return int(stat[11]) + int(stat[12])

    start = monotonic()
    before = ticks()
    sleep(10)
    delta = ticks() - before
    seconds = monotonic() - start
    return dict(ticks=delta, seconds=round(seconds, 3),
                cpu_pct=round(100 * delta / os.sysconf("SC_CLK_TCK") / seconds, 3),
                **memory(proc.pid))


def generate(folder):
    def gst(*parts):
        subprocess.run(["gst-launch-1.0", "-q", *parts], check=True)

    for width, height, count in [(3840, 2160, 1), (1920, 1080, 100)]:
        sub = folder / str(width)
        sub.mkdir()
        for parity, ext, encoder in [(0, "jpg", "jpegenc"), (1, "png", "pngenc")]:
            gst("videotestsrc", "pattern=smpte", f"num-buffers={count}", "!",
                f"video/x-raw,format=I420,width={width},height={height}", "!",
                "videobalance", f"hue={parity}", "!", "videoconvert", "!", encoder,
                "!", "multifilesink", f"location={sub}/%03d-{parity}.{ext}")
    gst("videotestsrc", "pattern=blink", "num-buffers=200", "!",
        "video/x-raw,format=I420,width=1920,height=1080,framerate=5/1", "!",
        "x264enc", "speed-preset=ultrafast", "!", "mp4mux", "!", "filesink",
        f"location={folder}/pause.mp4")


def measure(folder):
    files = sorted((folder / "3840").iterdir())
    times = {"jpg": [], "png": []}
    for i, index in enumerate([0, 1] + [0, 1, 1, 0] * 3):
        with launch(files[index]) as (proc, start):
            visible(proc, index)
            elapsed = round((monotonic() - start) * 1000, 2)
            if i >= 2:
                times[files[index].suffix[1:]].append(elapsed)
    print("Startup", times)
    report = dict(startup_ms=times, median_ms={k: median(v) for k, v in times.items()})
    paths = sorted((folder / "1920").iterdir())
    checkpoints = {}
    with launch(paths[0]) as (proc, _):
        for n in range(400):
            if n:
                key(0xff53)  # Right
            visible(proc, n)
            sleep(.08)
            if n + 1 in (1, 25, 50, 100, 150, 200, 250, 300, 350, 400):
                checkpoints[n + 1] = memory(proc.pid)
                print(n + 1, checkpoints[n + 1])
        sleep(2)
        report["navigation_mib"] = checkpoints
        report["image_idle"] = idle(proc)
    with launch(folder / "pause.mp4") as (proc, _):
        # Confirm the alternating H.264 frames before pausing.
        for _ in range(2):
            wait_for(proc, lambda v: v > 0xeeeeee)
            wait_for(proc, lambda v: v < 0x111111)
        key(0x20)
        sleep(2)
        paused = pixel()
        report["video_idle"] = idle(proc)
        for _ in range(15):
            if pixel() != paused:
                raise RuntimeError("Video still playing")
            sleep(.05)
        key(0x20)
        wait_for(proc, lambda v: v != paused)
    return report


if __name__ == "__main__":
    if os.environ.get("VIEWER_PRIVATE_XVFB") != "1":
        raise SystemExit("Only run in a private Xvfb session")
    with tempfile.TemporaryDirectory(dir="target") as tmp:
        generate(Path(tmp))
        result = measure(Path(tmp))
        print(result)
        Path("target/viewer-report.json").write_text(json.dumps(result, indent=2) + "\n")
