"""Reference STT/TTS backends for TinCan's Python bridge (cargo feature `python`).

A backend is a class. TinCan instantiates it once per worker thread with the `options` table
from the config as keyword arguments, then calls it for every utterance or sentence.

STT contract:
    def transcribe(self, pcm: bytes, sample_rate: int, language: str = None) -> str
        pcm is mono signed 16-bit little-endian audio. `language` is passed only when a
        client sets it.

TTS contract:
    sample_rate: int                      # attribute: rate of the audio synthesize() returns
    voices: list[str]                     # optional attribute: lets TinCan validate voice names
    def synthesize(self, text: str, voice: str = None, speed: float = None) -> bytes
        returns mono signed 16-bit little-endian audio. `voice` and `speed` are passed only
        when a request sets them.

Exceptions are reported in the server log with their traceback. These examples only
exercise the bridge; copy one as the starting point for wrapping a real model.
"""

import math
import struct


class LengthStt:
    """Transcribes every utterance as a description of its length."""

    def __init__(self, **_options):
        pass

    def transcribe(self, pcm: bytes, sample_rate: int, language: str = None) -> str:
        seconds = len(pcm) / 2 / sample_rate
        suffix = f" ({language})" if language else ""
        return f"heard {seconds:.1f} seconds{suffix}"


class ToneTts:
    """Speaks every sentence as a beep whose length follows the text length. Each voice is a
    different pitch."""

    voices = ["low", "mid", "high"]
    _pitch = {"low": 220.0, "mid": 440.0, "high": 880.0}

    def __init__(self, sample_rate=24000, frequency=440.0, seconds_per_char=0.03, fail_on=None):
        self.sample_rate = int(sample_rate)
        self.frequency = float(frequency)
        self.seconds_per_char = float(seconds_per_char)
        self.fail_on = fail_on

    def synthesize(self, text: str, voice: str = None, speed: float = None) -> bytes:
        if self.fail_on and self.fail_on in text:
            raise ValueError(f"refusing to say {text!r}")
        seconds = max(0.2, len(text) * self.seconds_per_char) / (speed or 1.0)
        n = int(self.sample_rate * seconds)
        frequency = self._pitch.get(voice, self.frequency)
        step = 2 * math.pi * frequency / self.sample_rate
        return struct.pack(f"<{n}h", *(int(8000 * math.sin(step * i)) for i in range(n)))
