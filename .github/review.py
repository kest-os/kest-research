"""Publish the Codex review status for one pull request."""

import json
import os
import re
import subprocess

CODEX = {"databaseId": 199175422}
SUMMARY = "<!-- codex-pull-request-review-summary -->"
REASONS = {
    "pending": "Waiting for Codex to review this commit",
    "failure": "Check the Codex summary and request a fresh review",
    "success": "Codex reviewed this commit",
}


def evidence(body):
    try:
        (payload,) = re.findall(r"^<!-- codex-review-state:v1 (.+) -->$", body, re.M)
        state = json.loads(payload)["code_review"]
    except (ValueError, KeyError, TypeError):
        return {}
    return state if isinstance(state, dict) else {}


def verdict(head, comments):
    summaries = [c for c in comments if c["author"] == CODEX and c["body"].startswith(SUMMARY)]
    if len(summaries) != 1:
        return "pending"
    summary = summaries[0]
    if summary["lastEditedAt"] and summary["editor"] != CODEX:
        return "failure"
    state = evidence(summary["body"])
    if not state:
        return "failure"
    if state.get("commit_sha") != head or state.get("status") != "completed":
        return "pending"
    return "success" if state.get("has_unresolved_findings") is False else "failure"


def api(endpoint, *options, **fields):
    command = ["gh", "api", endpoint, *options]
    for key, value in fields.items():
        command.extend(["-F", f"{key}={value}"])
    return subprocess.check_output(command, text=True).strip()


def comments(number, head):
    query = """
    query($owner: String!, $repo: String!, $pr: Int!, $endCursor: String) {
      repository(owner: $owner, name: $repo) {
        pullRequest(number: $pr) {
          headRefOid baseRefName
          comments(first: 100, after: $endCursor) {
            pageInfo { hasNextPage endCursor }
            nodes {
              author { ... on Bot { databaseId } }
              editor { ... on Bot { databaseId } }
              lastEditedAt body
            }
          }
        }
      }
    }"""
    pages = api(
        "graphql", "--paginate", "--slurp", query=query, owner="{owner}", repo="{repo}", pr=number
    )
    pulls = [page["data"]["repository"]["pullRequest"] for page in json.loads(pages)]
    if any(pr["headRefOid"] != head for pr in pulls):
        raise RuntimeError("The head changed while reading comments")
    # The status stays with the commit, even if another pull request brings it
    # to main. A review against any other branch may have seen only a part of
    # what main would receive, so it does not count.
    if any(pr["baseRefName"] != "main" for pr in pulls):
        return []
    return [c for pr in pulls for c in pr["comments"]["nodes"]]


def publish(head, state):
    api(
        "repos/{owner}/{repo}/statuses/" + head,
        context="Codex review",
        state=state,
        description=REASONS[state],
    )


def revision(event):
    # Comment events can arrive out of order. Only live evidence can allow a merge.
    number = event["issue"]["number"]
    try:
        return number, api(f"repos/{{owner}}/{{repo}}/pulls/{number}", "--jq", ".head.sha")
    except subprocess.CalledProcessError:
        # The connector can still identify a commit to block if the lookup fails.
        body = event["comment"]["body"]
        if event["sender"]["id"] == CODEX["databaseId"] and body.startswith(SUMMARY):
            sha = evidence(body).get("commit_sha")
            if isinstance(sha, str) and re.fullmatch("[0-9a-f]{40}", sha):
                publish(sha, "pending")
        raise


def refresh(event):
    number, head = revision(event)
    # A failed read must leave the commit blocked, even after an earlier success.
    publish(head, "pending")
    state = verdict(head, comments(number, head))
    if state != "pending":
        publish(head, state)


if __name__ == "__main__":
    with open(os.environ["GITHUB_EVENT_PATH"]) as event:
        refresh(json.load(event))
