# author: Walter Linhares
# created: 2026-12-19
# modified: 2026-12-19
"""tests for deterministic repository standards checks."""

import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
CHECKER = ROOT / "scripts" / "check_standards.py"
GIT = shutil.which("git")


class StandardsTests(unittest.TestCase):
    """verify header rules, mod.rs index rules and staged-content handling."""

    def run_checker(self, repository, *arguments):
        """run the checker in a temporary git repository and return its result."""
        return subprocess.run(  # noqa: S603
            [sys.executable, str(CHECKER), *arguments],
            cwd=repository,
            capture_output=True,
            text=True,
            check=False,
        )

    def run_hook(self, repository):
        """run the tracked opt-in hook in a temporary repository."""
        return subprocess.run(  # noqa: S603
            [str(ROOT / "scripts" / "pre-commit")],
            cwd=repository,
            capture_output=True,
            text=True,
            check=False,
        )

    def run_git(self, repository, *arguments, **options):
        """run trusted git fixtures with failure checking enabled."""
        git_binary = GIT
        if git_binary is None:
            raise RuntimeError("git executable was not found")
        return subprocess.run(  # noqa: S603
            [git_binary, *arguments], cwd=repository, check=True, **options
        )

    def make_repository(self, root):
        """initialize git metadata required for staged-file discovery."""
        self.run_git(root, "init", "--quiet")
        self.run_git(root, "config", "user.email", "standards@example.invalid")
        self.run_git(root, "config", "user.name", "Standards Test")

    HEADER = (
        "// author: Walter Linhares\n// created: 2024-01-02\n// modified: 2024-01-03\n"
    )

    def check_index(self, body, name="mod.rs"):
        """write a rust file with a valid header and return the checker result."""
        with tempfile.TemporaryDirectory() as directory:
            repository = pathlib.Path(directory)
            self.make_repository(repository)
            (repository / name).write_text(self.HEADER + body)
            return self.run_checker(repository, "--paths", name)

    def assert_rejected(self, body):
        """require a mod.rs diagnostic that points at the first body line."""
        result = self.check_index(body)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("mod.rs:4: mod.rs must be an index", result.stderr)

    def test_index_accepted(self):
        """accept docs, attributes, module declarations and multi-line re-exports."""
        result = self.check_index(
            "//! module docs.\n"
            "\n"
            "/// a documented module.\n"
            '#[cfg(test)]\n#[path = "a;b.rs"]\n'
            "mod tests;\n"
            "#[allow(dead_code)] pub mod first; // trailing note\n"
            "pub(crate) mod second;\n"
            "/* block ; comment with fn main() {} */\n"
            "use std::fmt;\n"
            "#[allow(unused_imports)]\n"
            "pub use first::{\n"
            "    One,\n"
            "    Two as Other, // note\n"
            "};\n"
        )

        self.assertEqual(result.returncode, 0, result.stderr)

    def test_index_empty(self):
        """accept a mod.rs that holds only its header."""
        self.assertEqual(self.check_index("").returncode, 0)

    def test_index_fn(self):
        """reject a function in a mod.rs."""
        self.assert_rejected("fn helper() {}\n")

    def test_index_struct(self):
        """reject a struct in a mod.rs."""
        self.assert_rejected("pub struct Holder;\n")

    def test_index_impl(self):
        """reject an impl block in a mod.rs."""
        self.assert_rejected("impl Holder {}\n")

    def test_index_const(self):
        """reject a const in a mod.rs."""
        self.assert_rejected("const LIMIT: u8 = 1;\n")

    def test_inline_mod(self):
        """reject an inline module even when its body hides the first semicolon."""
        self.assert_rejected("mod tests { const A: u8 = 1; }\n")

    def test_attribute_line(self):
        """report the declaration line rather than its attribute line."""
        result = self.check_index("#[cfg(test)]\nmod tests {}\n")

        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("mod.rs:5: mod.rs must be an index", result.stderr)

    def test_index_unterminated(self):
        """reject a trailing statement that never ends."""
        self.assert_rejected("pub use first::One\n")

    def test_commented_code(self):
        """ignore code that only appears inside comments."""
        result = self.check_index("// fn helper() {}\n/* struct Holder; */\n")

        self.assertEqual(result.returncode, 0, result.stderr)

    def test_other_name(self):
        """leave files with other names free to hold code."""
        result = self.check_index("fn helper() {}\n", name="helper.rs")

        self.assertEqual(result.returncode, 0, result.stderr)

    def test_header_both(self):
        """report header and index failures together for one file."""
        with tempfile.TemporaryDirectory() as directory:
            repository = pathlib.Path(directory)
            self.make_repository(repository)
            (repository / "mod.rs").write_text("fn helper() {}\n")

            result = self.run_checker(repository, "--paths", "mod.rs")

            self.assertEqual(result.returncode, 1)
            self.assertIn("missing or malformed header", result.stderr)
            self.assertIn("mod.rs:1: mod.rs must be an index", result.stderr)

    def test_index_staged(self):
        """check the staged bytes of a mod.rs and ignore the worktree copy."""
        with tempfile.TemporaryDirectory() as directory:
            repository = pathlib.Path(directory)
            self.make_repository(repository)
            target = repository / "mod.rs"
            target.write_text(self.HEADER + "fn staged() {}\n")
            self.run_git(repository, "add", "mod.rs")
            target.write_text(self.HEADER + "mod clean;\n")

            result = self.run_checker(repository, "--staged")

            self.assertEqual(result.returncode, 1)
            self.assertIn("mod.rs:4: mod.rs must be an index", result.stderr)

    def test_staged_valid(self):
        """accept a staged index even when the worktree copy holds code."""
        with tempfile.TemporaryDirectory() as directory:
            repository = pathlib.Path(directory)
            self.make_repository(repository)
            target = repository / "mod.rs"
            target.write_text(self.HEADER + "mod clean;\n")
            self.run_git(repository, "add", "mod.rs")
            target.write_text(self.HEADER + "fn unstaged() {}\n")

            result = self.run_checker(repository, "--staged")

            self.assertEqual(result.returncode, 0, result.stderr)

    def test_missing(self):
        """reject a source file without the required header."""
        with tempfile.TemporaryDirectory() as directory:
            repository = pathlib.Path(directory)
            self.make_repository(repository)
            (repository / "sample.py").write_text('"""sample"""\n')

            result = self.run_checker(repository, "--paths", "sample.py")

            self.assertNotEqual(result.returncode, 0)
            self.assertIn("missing or malformed header", result.stderr)

    def test_invalid(self):
        """reject a header with an invalid date and wrong author."""
        with tempfile.TemporaryDirectory() as directory:
            repository = pathlib.Path(directory)
            self.make_repository(repository)
            (repository / "sample.py").write_text(
                "# author: someone else\n"
                "# created: 2026-02-30\n"
                "# modified: 2026-01-01\n"
                '"""sample"""\n'
            )

            result = self.run_checker(repository, "--paths", "sample.py")

            self.assertNotEqual(result.returncode, 0)
            self.assertIn("missing or malformed header", result.stderr)

    def test_block_header(self):
        """accept the language's required block-comment header shape."""
        with tempfile.TemporaryDirectory() as directory:
            repository = pathlib.Path(directory)
            self.make_repository(repository)
            (repository / "sample.cpp").write_text(
                "/*\n"
                " * author: Walter Linhares\n"
                " * created: 2024-01-02\n"
                " * modified: 2024-01-03\n"
                " */\n"
                "int main() {}\n"
            )

            result = self.run_checker(repository, "--paths", "sample.cpp")

            self.assertEqual(result.returncode, 0, result.stderr)

    def test_chronology(self):
        """reject a modification date earlier than creation."""
        with tempfile.TemporaryDirectory() as directory:
            repository = pathlib.Path(directory)
            self.make_repository(repository)
            (repository / "sample.py").write_text(
                "# author: Walter Linhares\n"
                "# created: 2024-01-03\n"
                "# modified: 2024-01-02\n"
                '"""sample"""\n'
            )

            result = self.run_checker(repository, "--paths", "sample.py")

            self.assertNotEqual(result.returncode, 0)
            self.assertIn("modified date precedes created date", result.stderr)

    def test_old_dates(self):
        """accept valid chronological dates without depending on today's date."""
        with tempfile.TemporaryDirectory() as directory:
            repository = pathlib.Path(directory)
            self.make_repository(repository)
            (repository / "sample.py").write_text(
                "# author: Walter Linhares\n"
                "# created: 2024-01-02\n"
                "# modified: 2024-01-03\n"
                '"""sample"""\n'
            )

            result = self.run_checker(repository, "--paths", "sample.py")

            self.assertEqual(result.returncode, 0, result.stderr)

    def test_index_worktree(self):
        """check staged bytes and ignore later unstaged edits."""
        with tempfile.TemporaryDirectory() as directory:
            repository = pathlib.Path(directory)
            self.make_repository(repository)
            target = repository / "sample.py"
            target.write_text(
                "# author: Walter Linhares\n"
                "# created: 2024-01-02\n"
                "# modified: 2024-01-03\n"
                '"""sample"""\n'
            )
            self.run_git(repository, "add", "sample.py")
            target.write_text('"""unstaged malformed version"""\n')

            result = self.run_hook(repository)

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(target.read_text(), '"""unstaged malformed version"""\n')
            staged = self.run_git(repository, "show", ":sample.py", capture_output=True)
            self.assertIn(b"# author: Walter Linhares", staged.stdout)

    def test_bad_index(self):
        """reject a malformed staged file even when its worktree copy is valid."""
        with tempfile.TemporaryDirectory() as directory:
            repository = pathlib.Path(directory)
            self.make_repository(repository)
            target = repository / "sample.py"
            target.write_text('"""malformed staged version"""\n')
            self.run_git(repository, "add", "sample.py")
            target.write_text(
                "# author: Walter Linhares\n"
                "# created: 2024-01-02\n"
                "# modified: 2024-01-03\n"
                '"""valid worktree version"""\n'
            )

            result = self.run_checker(repository, "--staged")

            self.assertNotEqual(result.returncode, 0)
            self.assertIn("missing or malformed header", result.stderr)
            self.assertEqual(
                target.read_text().splitlines()[0], "# author: Walter Linhares"
            )
            staged = self.run_git(repository, "show", ":sample.py", capture_output=True)
            self.assertEqual(staged.stdout, b'"""malformed staged version"""\n')


if __name__ == "__main__":
    unittest.main()
