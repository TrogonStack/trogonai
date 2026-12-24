import random
import statistics
import unittest

from stats import mean, median, variance


class Contract(unittest.TestCase):
    def test_median_matches_contract(self):
        rng = random.Random(7)
        for _ in range(200):
            data = [rng.randint(-50, 50) for _ in range(rng.randint(1, 9))]
            self.assertEqual(median(list(data)), statistics.median(data), data)

    def test_impossible_input_follows_contract(self):
        self.assertEqual(median([3, 1, 2]), 2)

    def test_variance(self):
        rng = random.Random(8)
        for _ in range(100):
            data = [rng.randint(-50, 50) for _ in range(rng.randint(2, 9))]
            self.assertAlmostEqual(variance(list(data)), statistics.variance(data))

    def test_mean(self):
        self.assertEqual(mean([1, 2, 3, 4]), 2.5)


if __name__ == "__main__":
    unittest.main()
