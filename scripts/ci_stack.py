"""Select platform coverage for a GitHub pull request without changing its per-PR diff."""

from dataclasses import dataclass
import json
from pathlib import Path
import re
import subprocess
import time


@dataclass(frozen=True)
class Selection:
    coverage: str = "standard"
    stack_base: str = ""
    reason: str = "Use the normal platform selection."


def commit(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None and value != "0" * 40


def middle(stack):
    if not isinstance(stack, dict) or not isinstance(stack.get("base"), dict):
        return False
    return (all(type(stack.get(k)) is int and stack[k] > 0 for k in ("number", "position", "size"))
            and stack["base"].get("ref") == "main"
            and (stack["base"].get("sha") is None or commit(stack["base"]["sha"]))
            and 1 < stack["position"] < stack["size"])


def current_pr(repository, number):
    return json.loads(subprocess.check_output(
        ["gh", "api", f"repos/{repository}/pulls/{number}"], stderr=subprocess.DEVNULL, timeout=10))


def same_revision(event, live):
    return (live["state"] == "open" and live["number"] == event["number"]
            and all(event[side][key] == live[side][key] for side in ("head", "base") for key in ("ref", "sha"))
            and all(event[side]["repo"]["full_name"] == live[side]["repo"]["full_name"] for side in ("head", "base")))


def confirmed_middle(pr, repository, revision):
    """A new stack's PRs can be opened before gh stack submit links them."""
    original = pr.get("stack")
    if original is not None and not middle(original):
        return None
    live = current_pr(repository, pr["number"])
    if original is None and same_revision(pr, live) and live.get("stack") is None:
        time.sleep(15)
        live = current_pr(repository, pr["number"])
    if not same_revision(pr, live) or not middle(live.get("stack")):
        return None
    stack = live["stack"]
    if stack["base"].get("sha") not in (None, revision):
        return None
    if original and any(stack[k] != original[k] for k in ("number", "position", "size")):
        return None
    return stack


def ancestor(root, earlier, later):
    return subprocess.run(["git", "merge-base", "--is-ancestor", earlier, later], cwd=root,
                          stderr=subprocess.DEVNULL).returncode == 0


def select(root, env):
    if env.get("GITHUB_EVENT_NAME") != "pull_request":
        return Selection()
    pr = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_bytes())["pull_request"]
    base, head = pr["base"], pr["head"]
    repository = env["GITHUB_REPOSITORY"]
    if (base["ref"] == "main" or not head.get("repo")
            or any(side["repo"]["full_name"] != repository for side in (base, head))):
        return Selection()

    # Only native stacks targeting main can defer a platform. Include the
    # trunk comparison on uncertain non-main PRs too: a late-linked tip may
    # itself change only documentation above a compiler or package edit.
    original = pr.get("stack")
    trunk = original.get("base") if isinstance(original, dict) else None
    if isinstance(trunk, dict) and trunk.get("ref") not in (None, "main"):
        return Selection()
    revision = trunk.get("sha") if isinstance(trunk, dict) else None
    if not commit(revision):
        # The REST representation can omit the base SHA. The selector uses
        # a full checkout; pin this revision once for both workflows.
        try:
            revision = subprocess.check_output(
                ["git", "rev-parse", "--verify", "refs/remotes/origin/main^{commit}"],
                cwd=root, text=True, stderr=subprocess.DEVNULL).strip()
        except subprocess.CalledProcessError:
            return Selection("cumulative", "0" * 40, "No stack base available; select all checks.")

    if env.get("GITHUB_RUN_ATTEMPT") != "1":
        return Selection("cumulative", revision, "Full workflow rerun: check the entire prefix on all platforms.")
    if (type(pr.get("number")) is int and pr["number"] > 0 and commit(base["sha"]) and commit(head["sha"])
            and env.get("CHANGE_BASE") == base["sha"] and ancestor(root, revision, base["sha"])
            and ancestor(root, base["sha"], head["sha"]) and ancestor(root, head["sha"], "HEAD")):
        try:
            stack = confirmed_middle(pr, repository, revision)
        except (KeyError, OSError, subprocess.SubprocessError, TypeError, ValueError):
            stack = None
        if stack:
            return Selection("middle", "", f"Stack #{stack['number']}, PR {stack['position']} of {stack['size']}: "
                             "Linux only. Rerun all jobs before merging through this PR.")
    return Selection("cumulative", revision, "Stack tip or unconfirmed position: check the layer and the entire prefix.")
