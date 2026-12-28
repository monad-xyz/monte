"""Test the trusted fork review workflow and its protected paths."""
from pathlib import Path
import os
import unittest
from unittest.mock import patch

from scripts.check_agent_settings import changed_files, main, protected_files, requires_review


ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"


class AgentSettingsWorkflowTests(unittest.TestCase):
    def test_label_edits_trigger_only_the_separate_review(self) -> None:
        tests = (WORKFLOWS / "tests.yml").read_text()
        review = (WORKFLOWS / "agent-settings.yml").read_text()
        self.assertNotRegex(tests, r"\b(?:un)?labeled\b")
        self.assertNotIn("agent-settings:", tests)
        self.assertIn("group: tests-", tests)
        self.assertIn("group: agent-settings-", review)
        self.assertIn("pull_request_target:", review)
        self.assertNotIn("  pull_request:\n", review)
        self.assertIn("ref: ${{ github.event.repository.default_branch }}", review)
        self.assertIn("persist-credentials: false", review)
        self.assertIn("run: python3 -I scripts/check_agent_settings.py", review)
        self.assertIn(
            "types: [opened, synchronize, reopened, edited, labeled, unlabeled, ready_for_review]",
            review,
        )

    def test_nested_and_executable_agent_inputs_require_review(self) -> None:
        for filename in (
            "AGENTS.md",
            "control-repo-example/AGENTS.md",
            "docs/CLAUDE.md",
            ".mcp.json",
            "docs/.mcp.json",
            ".codex/hooks.json",
            ".github/copilot-instructions.md",
            ".github/instructions/venue.instructions.md",
            ".github/workflows/agent-settings.yml",
            ".github/actions/setup/action.yml",
            "scripts/check_agent_settings.py",
            ".cursor/rules/project.mdc",
            ".devcontainer/devcontainer.json",
            "examples/maintainer-hooks/command-guard.sh",
            "skills/review/SKILL.md",
        ):
            with self.subTest(filename=filename):
                self.assertTrue(requires_review(filename))
        for filename in ("README.md", "docs/glossary.md", "src/engine.rs"):
            with self.subTest(filename=filename):
                self.assertFalse(requires_review(filename))

    def test_fork_revision_is_bound_to_current_head(self) -> None:
        sha = "a" * 40
        pr = {"head": {"sha": sha, "repo": {"full_name": "someone/monte"}}}
        self.assertEqual(
            protected_files(pr, ["docs/CLAUDE.md", "README.md"], "monad-xyz/monte", sha),
            ["docs/CLAUDE.md"],
        )
        with self.assertRaisesRegex(ValueError, "head changed"):
            protected_files(pr, ["docs/CLAUDE.md"], "monad-xyz/monte", "b" * 40)

    def test_file_listing_reads_every_page_and_old_name_on_rename(self) -> None:
        first = [{"filename": f"file-{i}"} for i in range(100)]
        second = [{"filename": "notes.md", "previous_filename": "docs/CLAUDE.md"}]
        with patch("scripts.check_agent_settings.request_json", side_effect=[first, second]) as request:
            filenames = changed_files("monad-xyz/monte", 42, 101, "dummy")
        self.assertEqual(len(filenames), 102)
        self.assertEqual(filenames[-1], "docs/CLAUDE.md")
        self.assertEqual(request.call_count, 2)

    def test_file_listing_fails_closed_when_incomplete(self) -> None:
        with self.assertRaisesRegex(ValueError, "3,000-file"):
            changed_files("monad-xyz/monte", 42, 3001, "dummy")
        with patch("scripts.check_agent_settings.request_json", return_value=[]):
            with self.assertRaisesRegex(ValueError, "truncated"):
                changed_files("monad-xyz/monte", 42, 1, "dummy")

    def test_only_a_label_for_the_current_head_approves_fork_changes(self) -> None:
        sha = "a" * 40
        env = {
            "GITHUB_REPOSITORY": "monad-xyz/monte",
            "PR_NUMBER": "42",
            "HEAD_SHA": sha,
            "GH_TOKEN": "dummy",
        }
        pr = {
            "head": {"sha": sha, "repo": {"full_name": "someone/monte"}},
            "base": {"sha": "c" * 40, "ref": "main"},
            "changed_files": 1,
            "labels": [{"name": "agent-ok-" + "b" * 40}],
        }
        files = [{"filename": "docs/CLAUDE.md"}]
        with patch.dict(os.environ, env), patch(
            "scripts.check_agent_settings.request_json", side_effect=[pr, files, pr]
        ):
            self.assertEqual(main(), 1)
        pr["labels"] = [{"name": "agent-ok-" + sha}]
        with patch.dict(os.environ, env), patch(
            "scripts.check_agent_settings.request_json", side_effect=[pr, files, pr]
        ):
            self.assertEqual(main(), 0)
