"""Writes the Music tests' signals (tests/music_files.rs) into a folder:
python make_tones.py <folder>. tone44.wav (44.1 kHz, 16-bit) and
tone48-24.wav (48 kHz, 24-bit), 8 seconds each: a chord rising and falling
between the channels, a sweep, and noise. Then encode each to FLAC with
Windows' own encoder:
    . .\audio\tools\transcode.ps1
    Convert-Audio <folder>\tone44.wav <folder> tone44.flac Flac Auto
"""
import sys
import wave

import numpy as np

folder = sys.argv[1]
rng = np.random.default_rng(7)


def make(path, rate, bits, seconds=8):
    t = np.arange(int(rate * seconds)) / rate
    chord = sum(np.sin(2 * np.pi * f * t + p) for f, p in [(220, 0), (277.18, 1), (329.63, 2), (440, 0.5)]) / 4
    sweep = np.sin(2 * np.pi * (50 * t + (8000 - 50) / (2 * seconds) * t * t))
    noise = rng.standard_normal(len(t)) * 0.05
    envelope = 0.5 + 0.5 * np.sin(2 * np.pi * 0.5 * t)
    left = 0.45 * chord * envelope + 0.25 * sweep + noise
    right = 0.45 * chord * (1 - envelope) - 0.2 * sweep + noise * 0.5
    full = (1 << (bits - 1)) - 1
    x = np.round(np.stack([left, right], 1).clip(-1, 1) * full).astype(np.int32)
    with wave.open(path, 'wb') as w:
        w.setnchannels(2)
        w.setsampwidth(bits // 8)
        w.setframerate(rate)
        if bits == 16:
            w.writeframes(x.astype('<i2').tobytes())
        else:
            w.writeframes(x.astype('<i4').view(np.uint8).reshape(-1, 4)[:, :3].tobytes())


make(f'{folder}/tone44.wav', 44100, 16)
make(f'{folder}/tone48-24.wav', 48000, 24)
