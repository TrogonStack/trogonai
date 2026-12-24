import unittest

import semver as S


class R1Parse(unittest.TestCase):
    def test_fields(self):
        v = S.parse(" v10.20.30-alpha.1.x-y ")
        self.assertEqual((v.major, v.minor, v.patch), (10, 20, 30))
        self.assertEqual(tuple(v.prerelease), ("alpha", 1, "x-y"))

    def test_rejects(self):
        for bad in ("1.2", "1.2.3.4", "01.2.3", "1.02.3", "1.2.03", "1.2.3-01", "1.2.3-", "1.2.3-a..b", "a.b.c", "", "vv1.2.3", "1.2.3-a_b"):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                S.parse(bad)

    def test_zero_ok(self):
        v = S.parse("0.0.0-0")
        self.assertEqual(tuple(v.prerelease), (0,))


class R2Str(unittest.TestCase):
    def test_roundtrip(self):
        for t in ("1.2.3", "0.0.1-alpha.0", "v3.4.5-rc.10"):
            self.assertEqual(str(S.parse(t)), t.lstrip("v"))


class R3Ordering(unittest.TestCase):
    ORDER = ["1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta", "1.0.0-beta.2", "1.0.0-beta.11", "1.0.0-rc.1", "1.0.0", "1.0.1", "1.1.0", "2.0.0"]

    def test_chain(self):
        vs = [S.parse(t) for t in self.ORDER]
        for a, b in zip(vs, vs[1:]):
            self.assertTrue(a < b, (str(a), str(b)))
            self.assertTrue(b > a)
            self.assertTrue(a <= b and b >= a)
            self.assertFalse(a == b)

    def test_equal_and_hash(self):
        a, b = S.parse("v1.2.3-rc.1"), S.parse("1.2.3-rc.1")
        self.assertEqual(a, b)
        self.assertEqual(hash(a), hash(b))
        self.assertEqual(len({a, b}), 1)


class R4Compare(unittest.TestCase):
    def test_values(self):
        self.assertEqual(S.compare("1.2.3", "1.2.3"), 0)
        self.assertEqual(S.compare("2.0.0", "1.99.99"), 1)
        self.assertEqual(S.compare("1.0.0-rc.1", "1.0.0"), -1)
        self.assertEqual(S.compare("1.0.0-2", "1.0.0-10"), -1)
        self.assertEqual(S.compare("1.0.0-a", "1.0.0-1"), 1)


class R5Sort(unittest.TestCase):
    def test_sort(self):
        got = S.sort_versions(["1.10.0", "1.2.0", "1.2.0-rc.1", "0.9.9", "1.2.0"])
        self.assertEqual(got, ["0.9.9", "1.2.0-rc.1", "1.2.0", "1.2.0", "1.10.0"])


class R6Bump(unittest.TestCase):
    def test_release_parts(self):
        self.assertEqual(S.bump("1.2.3", "major"), "2.0.0")
        self.assertEqual(S.bump("1.2.3", "minor"), "1.3.0")
        self.assertEqual(S.bump("1.2.3", "patch"), "1.2.4")
        self.assertEqual(S.bump("1.2.3-rc.1", "major"), "2.0.0")
        self.assertEqual(S.bump("1.2.3-rc.1", "minor"), "1.3.0")

    def test_patch_on_prerelease(self):
        self.assertEqual(S.bump("1.2.3-rc.1", "patch"), "1.2.3")

    def test_prerelease(self):
        self.assertEqual(S.bump("1.0.0-rc.1", "prerelease"), "1.0.0-rc.2")
        self.assertEqual(S.bump("1.0.0-rc", "prerelease"), "1.0.0-rc.0")
        self.assertEqual(S.bump("1.2.3", "prerelease"), "1.2.4-0")

    def test_bad_part(self):
        with self.assertRaises(ValueError):
            S.bump("1.2.3", "build")


class R7Ranges(unittest.TestCase):
    def check(self, rng, yes, no):
        for v in yes:
            self.assertTrue(S.satisfies(v, rng), (v, rng))
        for v in no:
            self.assertFalse(S.satisfies(v, rng), (v, rng))

    def test_exact(self):
        self.check("1.2.3", ["1.2.3"], ["1.2.4"])
        self.check("=1.2.3", ["1.2.3"], ["1.2.2"])

    def test_inequalities(self):
        self.check(">1.2.3", ["1.2.4"], ["1.2.3"])
        self.check(">=1.2.3", ["1.2.3", "2.0.0"], ["1.2.2"])
        self.check("<1.2.3", ["1.2.2", "1.2.3-rc.1"], ["1.2.3"])
        self.check("<=1.2.3", ["1.2.3"], ["1.2.4"])

    def test_caret(self):
        self.check("^1.2.3", ["1.2.3", "1.9.9"], ["2.0.0", "1.2.2"])
        self.check("^0.2.3", ["0.2.9"], ["0.3.0", "0.2.2"])
        self.check("^0.0.3", ["0.0.3"], ["0.0.4"])

    def test_tilde(self):
        self.check("~1.2.3", ["1.2.3", "1.2.99"], ["1.3.0"])

    def test_star_and_sets(self):
        self.check("*", ["0.0.0", "9.9.9-x"], [])
        self.check(">=1.0.0 <2.0.0", ["1.5.0"], ["2.0.0", "0.9.0"])
        self.check("<1.0.0 || >=3.0.0", ["0.5.0", "3.1.0"], ["2.0.0"])

    def test_prerelease_ordinary(self):
        self.check(">=1.0.0-rc.1", ["1.0.0-rc.2", "1.0.0"], ["1.0.0-beta"])

    def test_malformed(self):
        for bad in ("^1.2", ">>1.2.3", "1.2.3 ||", "abc"):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                S.satisfies("1.2.3", bad)


class R8MaxSatisfying(unittest.TestCase):
    def test_max(self):
        vs = ["1.2.3", "1.4.0", "2.0.0", "1.4.0-rc.1"]
        self.assertEqual(S.max_satisfying(vs, "^1.2.0"), "1.4.0")
        self.assertIsNone(S.max_satisfying(vs, ">=3.0.0"))


if __name__ == "__main__":
    unittest.main()
