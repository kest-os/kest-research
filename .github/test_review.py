"""Exercise the review policy without a GitHub token or network access."""

import json
import subprocess
import unittest
from unittest.mock import call, patch

import review

HEAD = "a" * 40
BOT = {"databaseId": 199175422}


def summary(**changes):
    state = dict(commit_sha=HEAD, status="completed", has_unresolved_findings=False)
    payload = json.dumps({"code_review": state | changes})
    body = f"<!-- codex-pull-request-review-summary -->\n<!-- codex-review-state:v1 {payload} -->"
    return dict(author=BOT, editor=BOT, lastEditedAt=True, body=body)


def page(sha, nodes, base="main"):
    pr = {"headRefOid": sha, "baseRefName": base, "comments": {"nodes": nodes}}
    return {"data": {"repository": {"pullRequest": pr}}}


class Verdict(unittest.TestCase):
    def test_only_one_authentic_summary_counts(self):
        good = summary()
        copied = good | {"author": {}}
        self.assertEqual(review.verdict(HEAD, [copied, good]), "success")
        for comments in ([], [copied], [good, good], [good | {"editor": None}]):
            self.assertNotEqual(review.verdict(HEAD, comments), "success")

    def test_exact_commit_and_completed_review_required(self):
        for stale in (summary(commit_sha=HEAD[:10]), summary(status="running")):
            self.assertEqual(review.verdict(HEAD, [stale]), "pending")

    def test_unresolved_or_unknown_findings_block_merging(self):
        for value in (True, None, 0):
            comment = summary(has_unresolved_findings=value)
            self.assertEqual(review.verdict(HEAD, [comment]), "failure")

    def test_a_broken_or_ambiguous_summary_fails(self):
        body = summary()["body"]
        for bad in (
            body.splitlines()[0],
            body.replace("v1", "v2"),
            body.replace("{", "!"),
            body + "\n" + body,
        ):
            self.assertEqual(review.verdict(HEAD, [summary() | {"body": bad}]), "failure")


class Refresh(unittest.TestCase):
    @patch("review.api", side_effect=[HEAD, "", OSError])
    def test_failed_read_revokes_previous_success(self, api):
        with self.assertRaises(OSError):
            review.refresh({"issue": {"number": 7}, "comment": summary()})
        _, write, read = api.call_args_list
        self.assertEqual(write.args, ("repos/{owner}/{repo}/statuses/" + HEAD,))
        self.assertEqual(write.kwargs["context"], "Codex review")
        self.assertEqual(write.kwargs["state"], "pending")
        self.assertEqual(read.args[0], "graphql")

    @patch("review.publish")
    @patch("review.comments", return_value=[summary()])
    @patch("review.api", return_value=HEAD)
    def test_late_comment_uses_live_head(self, lookup, read, publish):
        review.refresh({"issue": {"number": 7}, "comment": summary(commit_sha="old")})
        read.assert_called_once_with(7, HEAD)
        self.assertEqual(publish.call_args_list, [call(HEAD, "pending"), call(HEAD, "success")])

    @patch("review.publish")
    @patch("review.api", side_effect=subprocess.CalledProcessError(1, "gh"))
    def test_event_can_only_block_if_head_lookup_fails(self, lookup, publish):
        event = {"issue": {"number": 7}, "sender": {"id": BOT["databaseId"]}, "comment": summary()}
        with self.assertRaises(subprocess.CalledProcessError):
            review.refresh(event)
        publish.assert_called_once_with(HEAD, "pending")

    @patch("review.api")
    def test_head_must_match_across_all_pages(self, query):
        query.return_value = json.dumps([page(HEAD, []), page(HEAD, [summary()])])
        self.assertEqual(review.comments(7, HEAD), [summary()])
        query.return_value = json.dumps([page(HEAD, [summary()]), page("changed", [])])
        with self.assertRaises(RuntimeError):
            review.comments(7, HEAD)

    @patch("review.api")
    def test_a_review_against_another_branch_does_not_count(self, query):
        query.return_value = json.dumps([page(HEAD, [summary()], base="other")])
        self.assertEqual(review.verdict(HEAD, review.comments(7, HEAD)), "pending")


if __name__ == "__main__":
    unittest.main()
