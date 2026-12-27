"""Build the portable directory from a UCRT64 installation, using Windows Python."""
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import time
import urllib.error
import urllib.request
import zipfile

PREFIX = Path(os.environ.get("UCRT_ROOT", ""))
OUT = Path("dist/Minimal Media")
PIXBUF = Path("lib/gdk-pixbuf-2.0/2.10.0")
# File playback, subtitles, audio devices and the encoders used by trim.
PLUGINS = """
coreelements typefindfunctions playback app gio autodetect opengl gtk4
audioconvert audioresample audioparsers audiomixer audiorate volume
wasapi wasapi2 directsound videoconvertscale videorate videocrop deinterlace
videoparsersbad d3d11 mediafoundation overlaycomposition compositor
subparse assrender pango dwrite closedcaption dvdsub
isomp4 matroska avi ogg wavparse wavenc flac vorbis opus opusparse theora
libav x264 vpx dav1d jpeg png mpg123 lame taglib id3demux id3tag apetag
alaw mulaw
""".split()
FONTS = {
    "FiraSans-Regular.ttf": "c29556a2719bf613ef3d5e070e40d903a8965d9c081beca1375dc1e6e0f93c23",
    "FiraSans-Medium.ttf": "cbc1842cbed8c1d1146ba7c9db97d8f28c9bedfd25f41c5b0e1259ca48622328",
    "FiraSans-SemiBold.ttf": "db0321f83eb3e9f527b8af384a1b3fefdc1039cf2b06fd39b3f61492bda9561c",
    "OFL.txt": "8f24842e9174beda18a556c2ae7d54f5dc444340c19a3a9ef77e23bca366adbd",
}


def copy(relative):
    src, dest = PREFIX / relative, OUT / relative
    dest.parent.mkdir(parents=True, exist_ok=True)
    if src.is_dir():
        shutil.copytree(src, dest, dirs_exist_ok=True)
    else:
        shutil.copy2(src, dest)


def dependencies():
    # Include imports of dynamically loaded plugins and helper programs too.
    pending = list(OUT.rglob("*.dll")) + list(OUT.rglob("*.exe"))
    seen = set()
    while pending:
        batch, pending = pending[:30], pending[30:]
        imports = subprocess.check_output(
            [PREFIX / "bin/objdump.exe", "-p", *batch], errors="replace", text=True
        )
        for name in re.findall(r"DLL Name:\s*(\S+)", imports):
            if name.lower() in seen:
                continue
            seen.add(name.lower())
            path = Path("bin") / name
            if (PREFIX / path).is_file():
                copy(path)
                pending.append(OUT / path)
            elif not (name.lower().startswith(("api-ms-", "ext-ms-"))
                      or (Path(os.environ["WINDIR"]) / "System32" / name).exists()):
                raise RuntimeError(f"Missing imported DLL {name}")


def fonts(folder):
    folder.mkdir(parents=True)
    for name, digest in FONTS.items():
        url = "https://raw.githubusercontent.com/google/fonts/main/ofl/firasans/" + name
        for attempt in range(4):
            try:
                with urllib.request.urlopen(url, timeout=45) as response:
                    data = response.read()
                break
            except urllib.error.HTTPError as error:
                if error.code not in (429, 500, 502, 503, 504) or attempt == 3:
                    raise
                time.sleep(2 ** (attempt + 1))
        if hashlib.sha256(data).hexdigest() != digest:
            raise ValueError(f"Font download changed: {name}")
        (folder / name).write_bytes(data)


def main():
    if not os.environ.get("UCRT_ROOT"):
        raise RuntimeError("Set UCRT_ROOT to the UCRT64 prefix")
    (OUT / "bin").mkdir(parents=True)
    shutil.copy2("target/release/mm.exe", OUT / "bin")
    shutil.copy2("target/launcher.exe", OUT / "Minimal Media.exe")
    shutil.copy2("LICENSE", OUT)
    shutil.copy2("scripts/windows/README.txt", OUT)
    fonts(OUT / "share/fonts/minimal-media")
    for name in PLUGINS:
        copy(f"lib/gstreamer-1.0/libgst{name}.dll")
    copy("libexec/gstreamer-1.0/gst-plugin-scanner.exe")
    for src in (PREFIX / PIXBUF / "loaders").glob("*.dll"):
        copy(src.relative_to(PREFIX))
    for data in ["share/icons/Adwaita", "share/icons/hicolor", "share/glib-2.0/schemas",
                 "share/mime", "share/licenses", "etc/fonts"]:
        if (PREFIX / data).exists():
            copy(data)
    subprocess.run([PREFIX / "bin/glib-compile-schemas.exe", OUT / "share/glib-2.0/schemas"], check=True)
    # Generate a relocatable cache. Never retain absolute CI machine paths.
    cache = subprocess.check_output([PREFIX / "bin/gdk-pixbuf-query-loaders.exe"])
    if b'libpixbufloader-png' not in cache or re.search(rb'^"[A-Za-z]:', cache, re.M):
        raise RuntimeError("Invalid or non-relocatable GdkPixbuf cache")
    (OUT / PIXBUF / "loaders.cache").write_bytes(cache)
    dependencies()
    shutil.copy2("target/packages.txt", OUT)
    with zipfile.ZipFile("dist/Minimal-Media-Windows-x64.zip", "w", zipfile.ZIP_DEFLATED) as archive:
        for file in sorted(OUT.rglob("*")):
            if file.is_file():
                archive.write(file, file.relative_to(OUT.parent))


if __name__ == "__main__":
    main()
