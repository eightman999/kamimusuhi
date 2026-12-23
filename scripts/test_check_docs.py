"""Exercise the documentation gate with in-memory changes, never edit the Wiki."""
import runpy
import unittest
from collections import Counter
from pathlib import Path


CHECK = runpy.run_path(str(Path(__file__).with_name("check-docs.py")))
API = CHECK["API"]


class DocumentationChecks(unittest.TestCase):
    def test_table_drift(self):
        source = CHECK["SRC"]
        routes = CHECK["resident_routes"]((source / "server.rs").read_text(encoding="utf-8"))
        commands = CHECK["cli_commands"]((source / "main.rs").read_text(encoding="utf-8"))
        markdown = API.read_text(encoding="utf-8")
        check = CHECK["check_tables"]
        self.assertEqual(check(markdown, routes, commands), [])
        for name in ("GET /health", "GET /capabilities", "GET /task/<id>", "OPTIONS *",
                     "kamimusuhi talk"):
            with self.subTest(name=name):
                changed = markdown.replace(f"| `{name}` |", f"| `{name}-obsolete` |")
                errors = check(changed, routes, commands)
                self.assertIn("missing entry " + name, errors)
                self.assertIn("stale entry " + name + "-obsolete", errors)
        duplicate = markdown + "\n| `GET /health` | duplicate |\n"
        self.assertIn("duplicate entry GET /health", check(duplicate, routes, commands))

    def test_bad_examples_and_links(self):
        for text, expected in [
            ("[wrong](./readme.md)", "incorrectly capitalized"),
            ("[absent](./missing.md)", "missing"),
            ("[section](./README.md#missing)", "missing section"),
            ("```json\n{x}\n```", "invalid JSON"),
            ("```bash\necho >\n```", "invalid shell"),
            ("```text\nnever closed", "unclosed code fence"),
        ]:
            with self.subTest(text=text):
                errors, _ = CHECK["check_page"](API, text, Counter())
                self.assertTrue(any(expected in error for error in errors), errors)

    def test_example_text_is_not_a_live_link(self):
        text = "```text\n[example](./absent.md)\n```\n[back](./README.md)"
        errors, links = CHECK["check_page"](API, text, Counter())
        self.assertEqual(errors, [])
        self.assertEqual(links, {CHECK["INDEX"]})


if __name__ == "__main__":
    unittest.main()
