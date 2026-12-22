"""Keep label-triggered fork review independent of the regular test suite."""
from pathlib import Path
import unittest


WORKFLOWS = Path(__file__).resolve().parents[1] / ".github" / "workflows"


class AgentSettingsWorkflowTests(unittest.TestCase):
    def test_label_edits_trigger_only_the_separate_review(self) -> None:
        tests = (WORKFLOWS / "tests.yml").read_text()
        review = (WORKFLOWS / "agent-settings.yml").read_text()
        self.assertNotRegex(tests, r"\b(?:un)?labeled\b")
        self.assertNotIn("agent-settings:", tests)
        self.assertIn("group: tests-", tests)
        self.assertIn("group: agent-settings-", review)
        self.assertIn("types: [opened, synchronize, reopened, labeled, unlabeled]", review)

    def test_approval_is_bound_to_the_current_fork_revision(self) -> None:
        review = (WORKFLOWS / "agent-settings.yml").read_text()
        self.assertIn("if: github.event.pull_request.head.repo.full_name != github.repository", review)
        self.assertIn(
            "contains(github.event.pull_request.labels.*.name, "
            "format('agent-ok-{0}', github.event.pull_request.head.sha))",
            review,
        )
