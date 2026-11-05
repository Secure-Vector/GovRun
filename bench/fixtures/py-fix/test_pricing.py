import unittest

from pricing import label, total


class PricingTest(unittest.TestCase):
    def test_total(self) -> None:
        self.assertEqual(total([1, 2]), 3)

    def test_label(self) -> None:
        self.assertEqual(label([1, 2]), "total: 3")


if __name__ == "__main__":
    unittest.main()
