"""Run with the isolated environment documented in docs/moss-live-p0.md."""

import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import moss_live_p0 as p


class FixtureTests(unittest.TestCase):
    def test_coordinates_and_invalid_points(self):
        _, _, truth = p.fixture(149)
        l, t, r, b = truth["box"]
        answer = {
            "x": (l + r) / 2 / (p.W - 1),
            "y": (t + b) / 2 / (p.H - 1),
            "document": truth["document"],
            "code": truth["code"],
        }
        result = p.score(truth, answer)
        self.assertTrue(
            result["code_match"] and result["document_match"] and result["hit"]
        )
        self.assertEqual(result["error_px"], 0)
        for invalid in [None, True, "0.5", -1, 2, float("nan"), float("inf"), 0]:
            self.assertFalse(p.score(truth, dict(answer, x=invalid))["hit"])
        self.assertFalse(p.score(truth, dict(answer, code=""))["code_match"])

    def test_video_round_trip_and_loop(self):
        for duration in (3, 10):
            base, flash, _ = p.fixture(151, small=True)
            frames, raw = p.encode(base, flash, duration)
            self.assertEqual(len(frames) % p.FPS, 0)
            self.assertEqual(
                p.packet(frames[-p.FPS], 16000)[:10],
                bytes.fromhex("06 803e000000000000 01"),
            )
            self.assertEqual(p.packet(frames[1], 3200)[9], 0)
            decoded = subprocess.check_output(
                [
                    "ffmpeg",
                    "-loglevel",
                    "error",
                    "-f",
                    "ivf",
                    "-i",
                    "pipe:0",
                    "-vf",
                    "crop=32:32:320:90",
                    "-pix_fmt",
                    "gray",
                    "-f",
                    "rawvideo",
                    "pipe:1",
                ],
                input=raw,
            )
            self.assertEqual(len(decoded), len(frames) * 1024)
            dark = [
                sum(decoded[i : i + 1024]) / 1024 < 130
                for i in range(0, len(decoded), 1024)
            ]
            self.assertEqual(
                [i for i, v in enumerate(dark) if v],
                list(range(p.FPS, p.FPS + duration)),
            )

    def test_offline_does_not_read_credentials_or_dial(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "offline"
            with (
                patch.object(p, "key", side_effect=AssertionError),
                patch.object(p, "connect", side_effect=AssertionError),
                patch("sys.argv", ["probe", "--out", str(out)]),
                patch("builtins.print"),
            ):
                p.main()
            result = json.loads((out / "result.json").read_text())
            self.assertFalse(result["live"])
            self.assertEqual(result["events"], {})

    def test_key_file_must_be_private(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch.dict(p.os.environ, {}, clear=True),
            patch.object(Path, "home", return_value=Path(tmp)),
        ):
            path = Path(tmp) / ".config/deskdive/moss-p0.key"
            path.parent.mkdir(parents=True)
            path.write_text("fixture")
            path.chmod(0o644)
            with self.assertRaises(ValueError):
                p.key()
            path.chmod(0o600)
            self.assertEqual(p.key(), "fixture")


if __name__ == "__main__":
    unittest.main()
