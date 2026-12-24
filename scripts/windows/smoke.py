"""Exercise the extracted ZIP on a fresh Windows runner with no MSYS2 setup."""
import ctypes as c
from ctypes import wintypes as w
import os
from pathlib import Path
import re
import shutil
import subprocess
import time
import zipfile

fixtures = Path("fixtures").resolve()
base = Path(os.environ["RUNNER_TEMP"]) / "Taşınabilir test"
with zipfile.ZipFile("Minimal-Media-Windows-x64.zip") as archive:
    archive.extractall(base)
root = base / "Minimal Media"
image = base / "şehir fotoğrafı #1.png"
shutil.copyfile("data/screenshots/ss1.png", image)
video = base / "probe.mp4"
shutil.copyfile("probe.mp4", video)
os.chdir(base)
os.environ["PATH"] = os.pathsep.join([str(Path(os.environ["WINDIR"]) / "System32"), os.environ["WINDIR"]])
user = c.WinDLL("user32")
callback = c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
user.EnumWindows.argtypes = [callback, w.LPARAM]
user.GetWindowTextW.argtypes = [w.HWND, w.LPWSTR, c.c_int]
user.IsWindowVisible.argtypes = [w.HWND]
user.PostMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]
windows = []
media = image


@callback
def find_window(hwnd, _):
    title = c.create_unicode_buffer(512)
    user.GetWindowTextW(hwnd, title, len(title))
    if user.IsWindowVisible(hwnd) and media.name in title.value:
        windows.append(hwnd)
    return True


with open("app.log", "wb") as log:
    subprocess.run([root / "Minimal Media.exe", image], stdout=log, stderr=log, check=True, timeout=30)
    for _ in range(60):
        time.sleep(0.5)
        user.EnumWindows(find_window, 0)
        if windows:
            user.PostMessageW(windows[0], 0x0010, 0, 0)  # WM_CLOSE
            break
time.sleep(1)
output = Path("app.log").read_text(encoding="utf8", errors="replace")
print(output)
if not windows:
    raise RuntimeError("The application did not show the image window")
if "Fira Sans available" not in output or "Failed to register portable font" in output:
    raise RuntimeError("Portable font registration failed")

# Use the launcher with its own environment before adding any DLL paths.
media = video
windows.clear()
env = dict(os.environ, MINIMAL_MEDIA_VIDEO_CAPS="1", GST_DEBUG_NO_COLOR="1",
           GST_DEBUG_FILE="gst.log", GST_DEBUG="basesink:5")
with open("video.log", "wb") as log:
    subprocess.run([root / "Minimal Media.exe", video], env=env, stdout=log, stderr=log,
                   check=True, timeout=30)
    for _ in range(60):
        time.sleep(0.5)
        output = Path("video.log").read_text(encoding="utf8", errors="replace")
        if "GStreamer playback reached end of stream" in output or "GStreamer playback error" in output:
            break
    user.EnumWindows(find_window, 0)
    for hwnd in windows:
        user.PostMessageW(hwnd, 0x0010, 0, 0)
print(output)
if not windows or "GStreamer playback reached end of stream" not in output:
    raise RuntimeError("Portable H.264 playback failed")
for pad in ("src", "sink"):
    if not re.search(fr'Negotiated video caps.*"{pad}"', output):
        raise RuntimeError(f"Missing negotiated caps for {pad}")
trace = Path("gst.log").read_text(encoding="utf8", errors="replace")
frames = re.search(r"gtk4paintablesink\d+> rendered: [1-9]\d*, dropped: \d+", trace)
if not frames:
    raise RuntimeError("No video frames rendered")
print(frames.group())

# Load only bundled libraries and plugins, from the relocated folder.
os.environ["PATH"] = str(root / "bin") + os.pathsep + os.environ["PATH"]
os.environ["GST_PLUGIN_SYSTEM_PATH_1_0"] = str(root / "lib/gstreamer-1.0")
os.environ["GST_PLUGIN_SCANNER_1_0"] = str(root / "libexec/gstreamer-1.0/gst-plugin-scanner.exe")
os.environ["GST_REGISTRY_1_0"] = str(base / "registry.bin")
os.environ["GDK_PIXBUF_MODULE_FILE"] = str(root / "lib/gdk-pixbuf-2.0/2.10.0/loaders.cache")
with os.add_dll_directory(str(root / "bin")):
    pixbuf = c.CDLL(str(root / "bin/libgdk_pixbuf-2.0-0.dll"))
    decode = getattr(pixbuf, "gdk_pixbuf_new_from_file_utf8", None) or pixbuf.gdk_pixbuf_new_from_file
    decode.restype = c.c_void_p
    if not decode(bytes(str(image), "utf8"), None):
        raise RuntimeError("Bundled PNG decoder failed")
    gst = c.CDLL(str(root / "bin/libgstreamer-1.0-0.dll"))
    gst.gst_init(None, None)
    gst.gst_element_factory_find.restype = c.c_void_p
    for element in "gtk4paintablesink playbin uridecodebin appsink wasapi2sink avdec_h264 avenc_aac x264enc mp4mux matroskamux lamemp3enc wavenc flacenc vorbisenc".split():
        if not gst.gst_element_factory_find(element.encode()):
            raise RuntimeError(f"Missing GStreamer element {element}")
        print("Found", element)

# The check executable is a CI artifact only. Windows loads the same DLLs
# as mm.exe from this bin directory, without MSYS2 or system plugins.
check = root / "bin/check.exe"
shutil.copyfile(fixtures / "check.exe", check)
env = dict(os.environ, MM_FIXTURES=str(fixtures), GST_PLUGIN_PATH_1_0="",
           GST_REGISTRY_1_0=str(base / "check-registry.bin"))
result = subprocess.run([check, "--ignored", "--nocapture"], env=env,
                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=120)
print(result.stdout.decode("utf8", errors="replace"))
result.check_returncode()
if b"test result: ok. 1 passed" not in result.stdout:
    raise RuntimeError("Missing portable codec test result")
