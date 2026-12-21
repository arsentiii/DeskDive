# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11,<13", "websockets>=15,<17"]
# ///
"""MOSS Live screen probe. No desktop capture, microphone, playback or actuation."""

import argparse
import asyncio
import hashlib
import json
import math
import os
import random
import stat
import struct
import subprocess
import tempfile
import time
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont
from websockets.asyncio.client import connect
from websockets.exceptions import InvalidStatus

ENDPOINT = "wss://api.mosi.cn/v1/realtime?model=moss-live-1.1"
W, H, FPS = 960, 540, 5
LABELS = ["Save", "Export", "Upload", "Share", "Preview", "Cancel"]
TOOL = {
    "type": "function",
    "name": "report_screen",
    "description": "Record an observation without clicking anything. Coordinates are normalized to 0..1.",
    "parameters": {
        "type": "object",
        "properties": {
            "document": {
                "type": "integer",
                "description": "Document number printed above the requested button",
            },
            "code": {
                "type": "string",
                "description": "Four digits in the earlier transient notification",
            },
            "x": {"type": "number", "description": "Center X from left, 0..1"},
            "y": {"type": "number", "description": "Center Y from top, 0..1"},
        },
        "required": ["document", "code", "x", "y"],
    },
}


def fixture(seed, small=False):
    rng = random.Random(seed)
    labels = rng.sample(LABELS, len(LABELS))
    target = rng.choice(LABELS)
    code = str(rng.randrange(1000, 10000))
    width, height = (92, 32) if small else (176, 60)
    boxes = {}
    base = Image.new("RGB", (W, H), "#edf2f8")
    draw = ImageDraw.Draw(base)

    def text(x, y, msg, size, color):
        draw.text(
            (x, y), msg, font=ImageFont.load_default(size), fill=color, anchor="mm"
        )

    draw.rectangle((0, 0, W, 74), "#142443")
    text(120, 37, "File workspace", 25, "white")
    for i, label in enumerate(labels):
        cx = 178 + (i % 3) * 302 + rng.randint(-26, 26)
        cy = 232 + (i // 3) * 186 + rng.randint(-22, 22)
        draw.rounded_rectangle((cx - 118, cy - 74, cx + 118, cy + 64), 12, fill="white")
        text(cx, cy - 47, f"Document {i + 1}", 18, "#485d79")
        box = (cx - width // 2, cy - height // 2, cx + width // 2, cy + height // 2)
        boxes[label] = box
        draw.rounded_rectangle(box, 8, fill="#2259bd")
        text(cx, cy, label, 17 if small else 25, "white")
    flash = base.copy()
    draw = ImageDraw.Draw(flash)
    draw.rounded_rectangle((302, 82, 658, 148), 10, fill="#123d35")
    text(480, 115, f"Code: {code}", 39, "white")
    return (
        base,
        flash,
        {
            "target": target,
            "document": labels.index(target) + 1,
            "box": boxes[target],
            "code": code,
        },
    )


def encode(base, flash, duration):
    # Finish with a complete static GOP so repeating it never needs an old reference.
    images = [base] * FPS + [flash] * duration + [base] * (2 * FPS + (-duration) % FPS)
    cmd = [
        "ffmpeg",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        f"{W}x{H}",
        "-r",
        str(FPS),
        "-i",
        "pipe:0",
        "-an",
        "-c:v",
        "libvpx",
        "-pix_fmt",
        "yuv420p",
        "-b:v",
        "900k",
        "-g",
        str(FPS),
        "-lag-in-frames",
        "0",
        "-auto-alt-ref",
        "0",
        "-f",
        "ivf",
        "pipe:1",
    ]
    raw = subprocess.run(
        cmd,
        input=b"".join(im.tobytes() for im in images),
        stdout=subprocess.PIPE,
        check=True,
        timeout=20,
    ).stdout
    if raw[:4] != b"DKIF" or raw[8:12] != b"VP80":
        raise ValueError("Expected VP8 IVF")
    frames = []
    pos = 32
    while pos < len(raw):
        size, pts = struct.unpack_from("<IQ", raw, pos)
        pos += 12
        frame = raw[pos : pos + size]
        if len(frame) != size or pts != len(frames) or not size:
            raise ValueError("Invalid IVF frame")
        frames.append(frame)
        pos += size
    if len(frames) != len(images) or frames[0][0] & 1 or frames[-FPS][0] & 1:
        raise ValueError("Missing frames or keyframe")
    return frames, raw


def packet(frame, samples):
    return struct.pack("<BQB", 6, samples, 1 - (frame[0] & 1)) + frame


def score(truth, reply):
    result = {
        "document_match": reply.get("document") == truth["document"],
        "code_match": str(reply.get("code")) == truth["code"],
        "hit": False,
    }
    x, y = reply.get("x"), reply.get("y")
    if not all(type(v) in (float, int) and 0 <= v <= 1 for v in (x, y)):
        return result
    px, py = x * (W - 1), y * (H - 1)
    l, t, r, b = truth["box"]
    result.update(
        hit=l <= round(px) <= r and t <= round(py) <= b,
        point=[round(px), round(py)],
        error_px=round(math.hypot(px - (l + r) / 2, py - (t + b) / 2), 1),
    )
    return result


def key():
    if os.getenv("MOSS_API_KEY"):
        return os.environ["MOSS_API_KEY"].strip()
    path = Path.home() / ".config/deskdive/moss-p0.key"
    if (
        path.is_symlink()
        or path.stat().st_mode & 0o077
        or not stat.S_ISREG(path.stat().st_mode)
    ):
        raise ValueError("Expected a private regular key file (chmod 600)")
    return path.read_text().strip()


def synthesize(target):
    with tempfile.TemporaryDirectory() as folder:
        audio = Path(folder) / "question.aiff"
        question = f"请观察屏幕，告诉我刚才闪过的四位数字，并定位 {target} 按钮，调用工具报告坐标和文档编号。"
        subprocess.run(
            ["say", "-v", "Tingting", "-r", "240", "-o", str(audio), question],
            check=True,
        )
        return subprocess.check_output(
            [
                "ffmpeg",
                "-loglevel",
                "error",
                "-i",
                str(audio),
                "-ar",
                "16000",
                "-ac",
                "1",
                "-f",
                "s16le",
                "pipe:1",
            ]
        )


async def probe(frames, target, log, speech, voice_tick):
    async with connect(
        ENDPOINT,
        additional_headers={"Authorization": "Bearer " + key()},
        open_timeout=12,
        close_timeout=3,
        max_size=4_000_000,
    ) as ws:

        async def send(action, **data):
            await ws.send(json.dumps(dict(action=action, **data)))

        async def receive():
            msg = await ws.recv()
            if isinstance(msg, bytes):
                log["audio_bytes"] += len(msg)
                return "audio", {}
            event = json.loads(msg)
            action, data = event["action"], event.get("data") or {}
            log["events"][action] = log["events"].get(action, 0) + 1
            if action == "error" or data.get("error"):
                log["error_code"] = data.get("code", action)
                raise RuntimeError(f"Rejected {action}: {data.get('code')}")
            if action == "response.ended":
                log["response_status"] = data.get("status")
            if action.startswith(("output.transcript.", "input.transcript.")):
                log[action.split(".")[0] + "_text"] = data.get("text", "")[:500]
            if action == "session.closed":
                log["usage"] = data.get("usage")
            return action, data

        async def wait_for(expected):
            async with asyncio.timeout(12):
                while True:
                    action, data = await receive()
                    if action == expected:
                        return data
                    if action == "session.closed":
                        raise RuntimeError("Session closed early")

        await send("attach_session", session_id=None)
        log["model"] = (await wait_for("session_attached")).get("actual_model_id")
        await send(
            "session.update",
            session={
                "tools": [TOOL],
                "instructions": "你是屏幕观察助手。从屏幕视频开始，记住闪现的Code四位数字。用户提问时，先读出四位数字及目标按钮上方的Document编号，再调用report_screen。按整幅画面宽高归一化按钮中心，原点在左上。不要猜测，未看到数字填空串，未看到编号填0。",
            },
        )
        await wait_for("session.updated")
        await send("media.mode", binary_protocol="tagged-v1")
        await send(
            "media.configure",
            playback="server",
            video={
                "stream": {
                    "codecs": ["vp8"],
                    "fps": FPS,
                    "max_long_side": W,
                    "keyframe_interval_ms": 1000,
                },
                "max_long_side": W,
                "interval_ms": 250,
            },
        )
        video = log["video"] = (await wait_for("media.configured"))["video"]
        stream = video["stream"]
        if (
            stream["codec"] != "vp8"
            or stream["fps"] < FPS
            or stream["max_long_side"] < W
            or stream["bitrate_kbps"] < 900
            or stream["keyframe_interval_ms"] < 1000
        ):
            raise RuntimeError("Incompatible negotiated stream")
        await send("mic_state", enabled=True)
        await send("video.state", source="screen", enabled=True)
        asked = None
        done = asyncio.Event()

        async def feed():
            nonlocal asked
            start = time.monotonic()
            tick = 0
            while not done.is_set():
                await asyncio.sleep(max(0, start + tick / 50 - time.monotonic()))
                if tick % (50 // FPS) == 0:
                    i = tick // (50 // FPS)
                    if i == len(frames) and not speech:
                        asked = time.monotonic()
                        prompt = (
                            f"请使用 report_screen 工具提交答案。回忆刚才屏幕顶部短暂出现后消失的四位数字，"
                            f"并在当前屏幕定位 {target} 蓝色按钮中心及其上方的Document编号。x、y 均为0到1的小数，左上角(0,0)，右下角(1,1)。"
                        )
                        await send(
                            "conversation.item.create",
                            item={"type": "message", "role": "user", "content": prompt},
                        )
                        await send(
                            "response.create",
                            event_id="probe",
                            response={
                                "instructions": "根据用户刚才的问题，先简短回答再调用report_screen记录结果。"
                            },
                        )
                    frame = (
                        frames[i]
                        if i < len(frames)
                        else frames[-FPS + (i - len(frames)) % FPS]
                    )
                    await ws.send(packet(frame, tick * 320))
                    log["frames"] += 1
                offset = (tick - voice_tick) * 640
                if speech and offset == 0:
                    asked = time.monotonic()
                chunk = speech[offset : offset + 640] if offset >= 0 else b""
                await ws.send(b"\0" + chunk.ljust(640, b"\0"))
                tick += 1

        async def listen():
            while True:
                action, data = await receive()
                if action == "session.closed":
                    raise RuntimeError("Session closed before report")
                if asked is None:
                    continue
                if action == "response.function_call_arguments.done":
                    if data.get("name") != TOOL["name"]:
                        raise RuntimeError("Unexpected tool")
                    args = data["arguments"]
                    log["reply"] = json.loads(args) if isinstance(args, str) else args
                    log["after_prompt_ms"] = (
                        round((time.monotonic() - asked) * 1000) - log["question_ms"]
                    )
                    done.set()
                    return
                if action == "response.ended":
                    done.set()
                    return

        try:
            async with asyncio.timeout(35), asyncio.TaskGroup() as group:
                group.create_task(feed())
                group.create_task(listen())
        finally:
            await send("video.state", source="screen", enabled=False)
            await send("session.close")
            async with asyncio.timeout(5):
                await wait_for("session.closed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--voice",
        action="store_true",
        help="Start synthesized speech at the flash onset",
    )
    mode.add_argument(
        "--voice-after",
        action="store_true",
        help="Start synthesized speech after the clip, like the text prompt",
    )
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--seed", type=int, default=149)
    parser.add_argument("--small", action="store_true")
    parser.add_argument("--flash-frames", type=int, choices=range(1, 21), default=10)
    parser.add_argument("--out", type=Path, required=True)
    opts = parser.parse_args()
    base, flash, truth = fixture(opts.seed, opts.small)
    frames, raw = encode(base, flash, opts.flash_frames)
    opts.out.mkdir(parents=True, exist_ok=False)
    (opts.out / "fixture.ivf").write_bytes(raw)
    base.save(opts.out / "final.png")
    flash.save(opts.out / "transient.png")
    log = {
        "seed": opts.seed,
        "truth": truth,
        "live": opts.live,
        "small": opts.small,
        "flash_ms": opts.flash_frames * 1000 // FPS,
        "sha256": hashlib.sha256(raw).hexdigest(),
        "events": {},
        "frames": 0,
        "audio_bytes": 0,
    }
    try:
        if opts.live:
            log["status"] = "error"
            speech = (
                synthesize(truth["target"]) if opts.voice or opts.voice_after else b""
            )
            voice_tick = len(frames) * 50 // FPS if opts.voice_after else 50
            log["mode"] = (
                "voice-after"
                if opts.voice_after
                else ("voice" if opts.voice else "text")
            )
            log["question_ms"] = len(speech) // 32
            asyncio.run(probe(frames, truth["target"], log, speech, voice_tick))
            log["score"] = score(truth, log["reply"]) if "reply" in log else None
            log["status"] = "reported" if "reply" in log else "no_report"
    except InvalidStatus as exc:
        log["http_status"] = exc.response.status_code
        log["retry_after"] = exc.response.headers.get("Retry-After")
        raise SystemExit(
            f"WebSocket handshake failed (HTTP {exc.response.status_code})"
        ) from None
    finally:
        (opts.out / "result.json").write_text(
            json.dumps(log, indent=2, ensure_ascii=False) + "\n"
        )
        print(json.dumps(log, ensure_ascii=False))


if __name__ == "__main__":
    main()
