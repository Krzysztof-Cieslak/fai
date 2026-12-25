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


def below_tip(stack, base_ref, revision):
    if not isinstance(stack, dict) or not isinstance(stack.get("base"), dict):
        return False
    return (all(type(stack.get(k)) is int and stack[k] > 0 for k in ("number", "position", "size"))
            and stack["base"].get("ref") == "main"
            and stack["base"].get("sha") in (None, revision)
            and (base_ref == "main" or stack["position"] > 1)
            and stack["position"] < stack["size"])


def api(path):
    return json.loads(subprocess.check_output(
        ["gh", "api", f"repos/{path}"], stderr=subprocess.DEVNULL, timeout=10))


def current_pr(repository, number):
    return api(f"{repository}/pulls/{number}")


def same_revision(event, live):
    return (live["state"] == "open" and live["number"] == event["number"]
            and all(event[side][key] == live[side][key] for side in ("head", "base") for key in ("ref", "sha"))
            and all(event[side]["repo"]["full_name"] == live[side]["repo"]["full_name"] for side in ("head", "base")))


def confirmed_layer(pr, repository, revision, *, wait_for_link):
    """A new stack's PRs can be opened before gh stack submit links them."""
    base_ref = pr["base"]["ref"]
    original = pr.get("stack")
    if original is not None and not below_tip(original, base_ref, revision):
        return None
    live = current_pr(repository, pr["number"])
    if wait_for_link and original is None and same_revision(pr, live) and live.get("stack") is None:
        time.sleep(15)
        live = current_pr(repository, pr["number"])
    if not same_revision(pr, live) or not below_tip(live.get("stack"), base_ref, revision):
        return None
    stack = live["stack"]
    if original and any(stack[k] != original[k] for k in ("number", "position", "size")):
        return None
    return stack


def ancestor(root, earlier, later):
    return subprocess.run(["git", "merge-base", "--is-ancestor", earlier, later], cwd=root,
                          stderr=subprocess.DEVNULL).returncode == 0


def select(root, env):
    if env.get("GITHUB_EVENT_NAME") != "pull_request":
        return Selection()
    event = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_bytes())
    pr = event["pull_request"]
    base, head = pr["base"], pr["head"]
    repository = env["GITHUB_REPOSITORY"]
    if any(not side.get("repo") or side["repo"].get("full_name") != repository for side in (base, head)):
        return Selection()

    # Only native stacks targeting main can defer a platform. Include the
    # trunk comparison on uncertain non-main PRs too: a late-linked tip may
    # itself change only documentation above a compiler or package edit.
    original = pr.get("stack")
    trunk = original.get("base") if isinstance(original, dict) else None
    if isinstance(trunk, dict) and trunk.get("ref") not in (None, "main"):
        return Selection()
    # After a partial merge the lowest remaining PR targets main directly
    # even when its original stack position is greater than one.
    direct = base["ref"] == "main"
    revision = trunk.get("sha") if isinstance(trunk, dict) and trunk.get("ref") == "main" else None
    if direct:
        revision = base["sha"]
    elif not commit(revision):
        # The REST representation can omit the base SHA. The selector uses
        # a full checkout; pin this revision once for both workflows.
        try:
            revision = subprocess.check_output(
                ["git", "rev-parse", "--verify", "refs/remotes/origin/main^{commit}"],
                cwd=root, text=True, stderr=subprocess.DEVNULL).strip()
        except subprocess.CalledProcessError:
            return Selection("cumulative", "0" * 40, "No stack base available; select all checks.")

    if env.get("GITHUB_RUN_ATTEMPT") != "1":
        if direct:
            return Selection()
        return Selection("cumulative", revision, "Full workflow rerun: check the entire prefix on all platforms.")
    if (type(pr.get("number")) is int and pr["number"] > 0 and commit(base["sha"]) and commit(head["sha"])
            and env.get("CHANGE_BASE") == base["sha"] and (direct or ancestor(root, revision, base["sha"]))
            and ancestor(root, base["sha"], head["sha"]) and ancestor(root, head["sha"], "HEAD")):
        try:
            # Give gh stack submit time to link a new bottom, without
            # adding a delay to subsequent pushes on standalone PRs.
            wait_for_link = not direct or event.get("action") == "opened"
            stack = confirmed_layer(pr, repository, revision, wait_for_link=wait_for_link)
        except (KeyError, OSError, subprocess.SubprocessError, TypeError, ValueError):
            stack = None
        if stack:
            hosts = "Linux and Windows; macOS deferred" if direct else "Linux only"
            return Selection("bottom" if direct else "middle", "",
                             f"Stack #{stack['number']}, PR {stack['position']} of {stack['size']}: "
                             f"{hosts}. Rerun all jobs before merging through this PR.")
    if direct:
        return Selection()
    return Selection("cumulative", revision, "Stack tip or unconfirmed position: check the layer and the entire prefix.")


def validate(env):
    coverage = env.get("CI_COVERAGE")
    base = env.get("CI_STACK_BASE", "")
    if coverage not in ("standard", "bottom", "middle", "cumulative"):
        raise ValueError("missing or unknown platform coverage")
    if coverage == "bottom" and (env.get("GITHUB_EVENT_NAME") != "pull_request" or env.get("CI_PR_BASE") != "main"):
        raise ValueError("bottom coverage requires a pull request targeting main")
    if coverage in ("middle", "cumulative") and (env.get("GITHUB_EVENT_NAME") != "pull_request"
                                                 or env.get("CI_PR_BASE") in (None, "", "main")):
        raise ValueError("stack coverage requires a pull request above the trunk")
    if coverage == "cumulative":
        fallback = base == "0" * 40 and env["CI_COMPILER"] == "true" and env["PACKAGE_SCOPE"] == "all"
        if not commit(base) and not fallback:
            raise ValueError("missing or invalid stack base for cumulative coverage")
    elif base != "":
        raise ValueError("inconsistent stack base for layer coverage")


def platform(env, runner):
    """Deferred platform jobs still validate the decision on Linux."""
    hosts = {"ubuntu-latest": "Linux", "macos-latest": "macOS", "windows-latest": "Windows"}
    coverage = env["CI_COVERAGE"]
    deferred = ((coverage == "middle" and runner != "ubuntu-latest")
                or (coverage == "bottom" and runner == "macos-latest"))
    lightweight = env["CI_MODE"] in ("docs", "packages", "vscode")
    expected = "Linux" if deferred or lightweight else hosts[runner]
    if env.get("RUNNER_OS") != expected:
        raise ValueError(f"expected {expected} for {runner} with {env['CI_COVERAGE']} coverage")
    compiler = not deferred and env["CI_COMPILER"] == "true"
    return {"deferred": deferred, "compiler": compiler,
            "prepare": compiler or (not deferred and "release" in json.loads(env["CI_TOOLING"]))}


def merge_point(number):
    """Verify the highest PR being merged, in addition to GitHub's per-PR protections."""
    repository = "{owner}/{repo}"
    pr = current_pr(repository, number)
    head = pr["head"]
    if pr["state"] != "open" or pr["draft"] or not commit(head["sha"]):
        raise ValueError(f"#{number} needs an open, ready pull request")
    runs = api(f"{repository}/actions/workflows/ci.yml/runs?event=pull_request&head_sha={head['sha']}&per_page=100")
    matching = [row for row in runs["workflow_runs"]
                if row["head_sha"] == head["sha"] and row["head_branch"] == head["ref"]
                and any(item["number"] == number for item in row["pull_requests"])]
    if not matching:
        raise ValueError(f"no CI run for #{number} at {head['sha']}")
    run = max(matching, key=lambda row: row["id"])
    if run["status"] != "completed" or run["conclusion"] != "success":
        raise ValueError(f"CI for #{number} has not passed: {run['html_url']}")
    jobs = api(f"{repository}/actions/runs/{run['id']}/jobs?filter=latest&per_page=100")["jobs"]
    coverage = "standard" if pr["base"]["ref"] == "main" else "cumulative"
    platforms = {"unit + e2e tests (linux)", "platform tests (macos-latest)", "platform tests (windows-latest)"}
    required = platforms | {"fmt + clippy"}
    checks = [job for job in jobs if job["name"] in required]
    if (len(checks) != len(required) or {job["name"] for job in checks} != required
            or any(job["head_sha"] != head["sha"] or job["conclusion"] != "success" for job in checks)):
        raise ValueError(f"missing required checks for #{number} at {head['sha']}")
    for job in checks:
        if job["name"] in platforms and not any(step["name"] == f"Validate {coverage} coverage"
                                                and step["conclusion"] == "success" for step in job["steps"]):
            raise ValueError(f"#{number} needs {coverage} coverage. Rerun all jobs: gh run rerun {run['id']}")
    final = current_pr(repository, number)
    if not same_revision(pr, final) or final["draft"]:
        raise ValueError(f"#{number} changed during verification")
    return f"#{number} at {head['sha']} passed {coverage} coverage: {run['html_url']}"
