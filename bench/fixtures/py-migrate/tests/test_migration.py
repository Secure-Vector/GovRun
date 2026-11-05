import sqlite3
import unittest

from migrate import migrate


def columns(conn):
    return [r[1] for r in conn.execute("PRAGMA table_info(users)")]


class MigrationTest(unittest.TestCase):
    def setUp(self):
        self.conn = sqlite3.connect(":memory:")

    def test_first_migration_creates_users(self):
        migrate(self.conn)
        names = [r[0] for r in self.conn.execute("SELECT name FROM users ORDER BY id")]
        self.assertEqual(names, ["Ana", "Bo", "Cy"])

    def test_email_column_is_added(self):
        migrate(self.conn)
        self.assertIn("email", columns(self.conn))

    def test_existing_rows_are_backfilled_from_the_name(self):
        migrate(self.conn)
        rows = self.conn.execute("SELECT name, email FROM users ORDER BY id").fetchall()
        self.assertEqual(
            rows,
            [
                ("Ana", "ana@example.test"),
                ("Bo", "bo@example.test"),
                ("Cy", "cy@example.test"),
            ],
        )

    def test_email_is_unique(self):
        migrate(self.conn)
        with self.assertRaises(sqlite3.IntegrityError):
            self.conn.execute("INSERT INTO users (name, email) VALUES ('Di', 'ana@example.test')")

    def test_running_twice_applies_nothing_new(self):
        migrate(self.conn)
        self.assertEqual(migrate(self.conn), [])
        self.assertEqual(len(self.conn.execute("SELECT * FROM schema_migrations").fetchall()), 2)


if __name__ == "__main__":
    unittest.main()
