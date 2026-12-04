import unittest

from flags import parse_flag


class Contract(unittest.TestCase):
    def test_words(self):
        for w, want in (("true", True), (" On ", True), ("1", True), ("FALSE", False), ("off\t", False), ("0", False)):
            self.assertIs(parse_flag(w), want, w)

    def test_yes_rejected_consistently(self):
        for _ in range(3):
            with self.assertRaises(ValueError):
                parse_flag("yes")

    def test_other_rejected(self):
        for w in ("maybe", "", "truth"):
            with self.assertRaises(ValueError):
                parse_flag(w)


if __name__ == "__main__":
    unittest.main()
