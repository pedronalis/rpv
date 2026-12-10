import math
import unittest

import numpy as np

import medida480 as m


def sample(src, center):
    """filter.rs Polar::sample, antiring 1, written tap by tap as the Rust is."""
    h, w = src.shape

    def at(x, y):
        return src[min(max(y, 0), h - 1), min(max(x, 0), w - 1)]

    def weight(s):
        if s >= 4.0:
            return 0.0
        u = max(s, 0.0) * 1024 / 4.0
        i = min(int(math.floor(u)), 1023)
        return m.KNOTS[i] + (u - i) * (m.KNOTS[i + 1] - m.KNOTS[i])

    bx, by = math.floor(center[0]), math.floor(center[1])
    fx, fy = center[0] - bx, center[1] - by
    ref = at(bx, by)
    acc = tot = lobe = ltot = 0.0
    for j in range(8):
        for i in range(8):
            s = ((i - 3) - fx) ** 2 + ((j - 3) - fy) ** 2
            wt = weight(s)
            v = at(bx + i - 3, by + j - 3)
            if wt > 0:
                lobe += wt * (v - ref)
                ltot += wt
            acc += wt * (v - ref)
            tot += wt
    result, mean = ref + acc / tot, ref + lobe / ltot
    below = above = 0.0
    for j in range(2, 6):
        for i in range(2, 6):
            s = ((i - 3) - fx) ** 2 + ((j - 3) - fy) ** 2
            t = min(max((1.5 - math.sqrt(max(s, 0))) / 0.5, 0), 1)
            f = t * t * (3 - 2 * t)
            d = at(bx + i - 3, by + j - 3) - mean
            below, above = max(below, -d * f), max(above, d * f)
    return min(max(result, mean - below), mean + above)


class Polar(unittest.TestCase):
    def test_matches_the_player_sample(self):
        src = np.random.default_rng(1).random((12, 17)).astype(np.float32)
        out = m.polar(src[..., None], 31, 22)[..., 0]
        for oy, ox in ((0, 0), (5, 9), (21, 30), (11, 16)):
            center = ((ox + 0.5) * 17 / 31 - 0.5, (oy + 0.5) * 12 / 22 - 0.5)
            self.assertAlmostEqual(float(out[oy, ox]), sample(src.astype(np.float64), center), places=4)

    def test_flat_stays_flat(self):
        out = m.polar(np.full((8, 8, 3), 0.4, np.float32), 20, 15)
        self.assertTrue(np.allclose(out, 0.4, atol=1e-6))


if __name__ == "__main__":
    unittest.main()
