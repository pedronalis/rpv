#!/usr/bin/python3
"""Generate the 64x64 blue-noise rank table used by rpv_image::noise::dither_blue.

Void-and-cluster (Ulichney, "The void-and-cluster method for dither array
generation", SPIE 1913, 1993) on a torus, Gaussian sigma 1.5, fixed seed.
Output: 4096 little-endian u16 ranks (a permutation of 0..4095), row-major.

Usage: python3 scripts/gen-blue-noise.py crates/rpv-image/src/blue_noise_64.bin
"""
import sys

import numpy as np

SIZE = 64
SIGMA = 1.5
SEED = 20261117


def kernel():
    d = np.minimum(np.arange(SIZE), SIZE - np.arange(SIZE)).astype(np.float64)
    g = np.exp(-(d[:, None] ** 2 + d[None, :] ** 2) / (2 * SIGMA * SIGMA))
    return g


def energy(pattern, g):
    return np.real(np.fft.ifft2(np.fft.fft2(pattern) * np.fft.fft2(g)))


def add(e, g, index, sign):
    y, x = divmod(index, SIZE)
    e += sign * np.roll(np.roll(g, y, axis=0), x, axis=1)


def tightest(e, pattern):
    # Highest energy among ones; ties resolved by lowest index (argmax is stable).
    return int(np.argmax(np.where(pattern, e, -np.inf)))


def largest_void(e, pattern):
    return int(np.argmin(np.where(pattern, np.inf, e)))


def main():
    out = sys.argv[1]
    g = kernel()
    n = SIZE * SIZE
    rng = np.random.default_rng(SEED)
    initial = np.zeros(n, dtype=bool)
    initial[rng.choice(n, n // 10, replace=False)] = True
    e = energy(initial.reshape(SIZE, SIZE).astype(np.float64), g).reshape(-1)
    # Relax the initial pattern into evenly spread minority pixels.
    while True:
        c = tightest(e, initial)
        initial[c] = False
        add(e.reshape(SIZE, SIZE), g, c, -1.0)
        v = largest_void(e, initial)
        if v == c:
            initial[c] = True
            add(e.reshape(SIZE, SIZE), g, c, 1.0)
            break
        initial[v] = True
        add(e.reshape(SIZE, SIZE), g, v, 1.0)
    ones = int(initial.sum())
    rank = np.full(n, -1, dtype=np.int64)
    # Phase 1: remove tightest clusters from the initial pattern.
    pattern = initial.copy()
    e = energy(pattern.reshape(SIZE, SIZE).astype(np.float64), g).reshape(-1)
    for r in range(ones - 1, -1, -1):
        c = tightest(e, pattern)
        pattern[c] = False
        add(e.reshape(SIZE, SIZE), g, c, -1.0)
        rank[c] = r
    # Phase 2: fill the largest voids up to half.
    pattern = initial.copy()
    e = energy(pattern.reshape(SIZE, SIZE).astype(np.float64), g).reshape(-1)
    for r in range(ones, n // 2):
        v = largest_void(e, pattern)
        pattern[v] = True
        add(e.reshape(SIZE, SIZE), g, v, 1.0)
        rank[v] = r
    # Phase 3: the minority is now the zeros; fill their tightest clusters.
    zeros = (~pattern).astype(np.float64)
    e = energy(zeros.reshape(SIZE, SIZE), g).reshape(-1)
    for r in range(n // 2, n):
        c = tightest(e, ~pattern)
        pattern[c] = True
        add(e.reshape(SIZE, SIZE), g, c, -1.0)
        rank[c] = r
    assert sorted(rank.tolist()) == list(range(n))
    with open(out, 'wb') as f:
        f.write(rank.astype('<u2').tobytes())


if __name__ == '__main__':
    main()
