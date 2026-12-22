"""Unit tests for the development-only playback sampler."""
from pathlib import Path
from runpy import run_path
import tempfile
import unittest

bench = run_path(str(Path(__file__).with_name("playback-benchmark.py")))


class PlaybackTests(unittest.TestCase):
    def test_diagnostic_is_not_a_count_of_all_copies(self):
        self.assertIsNone(bench["texture_path"]("No debug data"))
        trace = ("Buffer is not contiguous, copying\nCreated frame using MemoryTextureBuilder\n"
                 "Created frame using MemoryTextureBuilder\nCreated frame using DmabufTextureBuilder")
        self.assertEqual(bench["texture_path"](trace), {
            "builders": {"MemoryTextureBuilder": 2, "DmabufTextureBuilder": 1},
            "noncontiguous_copies": 1,
        })

    def test_caps(self):
        log = ('Negotiated video caps element=vah264dec0 \x1b[3mpad\x1b[0m="src" '
               'memory="DMABuf" format="DMA_DRM" drm_format="NV12:0x0100000000000002"\n'
               'Negotiated video caps element=gtk4paintablesink0 pad="sink" memory="SystemMemory" format="I420"')
        path = bench["caps"](log)
        self.assertEqual(path["src"]["drm_format"], "NV12:0x0100000000000002")
        self.assertEqual(path["sink"]["format"], "I420")

    def test_drm_duplicate_fds_and_unavailable_counters(self):
        with tempfile.TemporaryDirectory() as folder:
            files = [Path(folder) / str(i) for i in range(3)]
            for f in files[:2]:
                f.write_text("drm-pdev: 0000:00:02.0\ndrm-client-id: 3\ndrm-engine-video: 500000000 ns\n")
            end = bench["drm_counters"](files)
        self.assertEqual(len(end), 1)
        self.assertEqual(bench["engine_usage"]({k: 0 for k in end}, end, 2), {"video": 25.0})
        self.assertEqual(bench["engine_usage"]({}, end, 2), {})
        self.assertEqual(bench["engine_usage"](end, {k: 0 for k in end}, 2), {})

    def test_gpu_counter_filter(self):
        data = ('"time","GPU Engine(pid_42_luid_0_engtype_VideoDecode)",'
                '"GPU Engine(pid_420_luid_0_engtype_VideoDecode)"\n'
                '"a","12.0","50"\n"b","18.0","50"\n')
        self.assertEqual(bench["windows_engines"](data, 42), {"VideoDecode": 15.0})
        self.assertEqual(bench["windows_engines"](data, 2), {})


if __name__ == "__main__":
    unittest.main()
