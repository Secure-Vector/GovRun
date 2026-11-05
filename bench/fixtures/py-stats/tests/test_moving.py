import unittest

from stats import moving_average


class MovingAverageTest(unittest.TestCase):
    def test_every_full_window_is_averaged(self):
        self.assertEqual(moving_average([1, 2, 3, 4, 5], 2), [1.5, 2.5, 3.5, 4.5])

    def test_window_equal_to_length_gives_one_value(self):
        self.assertEqual(moving_average([2, 4, 6], 3), [4.0])

    def test_window_of_one_is_the_input(self):
        self.assertEqual(moving_average([7, 8], 1), [7.0, 8.0])

    def test_window_longer_than_input_gives_nothing(self):
        self.assertEqual(moving_average([1, 2], 5), [])

    def test_bad_window_raises(self):
        with self.assertRaises(ValueError):
            moving_average([1, 2], 0)


if __name__ == "__main__":
    unittest.main()
