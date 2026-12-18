"""Decide whether this main commit should enter the Windows release build."""

import json
import os
import re
import subprocess
import tomllib
from pathlib import Path

BOOTSTRAP_PARENT = "a3faa0c831d84b091afac2aa0dd567f482c6ccdc"
BOOTSTRAP_FILES = {".github/release_plan.py", ".github/workflows/release.yml", "CONTRIBUTING.md"}
BOOTSTRAP_NOTES = """- Caps Lock now switches layouts while Rasklad has focus.
- Choose window colors and title bar shading in Settings.
- Choose whether Rasklad asks for administrator rights at startup.
- Diagnostics report Windows 11 correctly."""


def git(*args):
    return subprocess.check_output(["git", *args])


def require(condition, message):
    if not condition:
        raise ValueError(message)


def package_version(sha):
    package = tomllib.loads(git("show", f"{sha}:Cargo.toml").decode())["package"]
    require(package["name"] == "rasklad", "Expected the Rasklad package.")
    version = package["version"]
    component = r"(?:0|[1-9][0-9]{0,8})"
    require(isinstance(version, str) and re.fullmatch(rf"{component}\.{component}\.{component}", version),
            "Expected a stable version in Cargo.toml.")
    return version


def release_trailers(sha):
    # Git parses only the final trailer block. A mention in the body is not an instruction.
    block = git("show", "-s", "--format=%(trailers:only,unfold)", sha).decode()
    values = {}
    for line in block.split("\n"):
        key, _, value = line.partition(":")
        if key.lower() not in ("release-now", "release-tag"):
            continue
        require(key in ("Release-Now", "Release-Tag") and key not in values and value.strip(),
                "Use one nonempty trailer per release option with its documented name.")
        values[key] = value.strip()
    return values


def for_push(event, head, version):
    before = event["before"]
    require(all(event.get(key) is False for key in ("created", "deleted", "forced"))
            and event["ref"] == "refs/heads/main" and event["after"] == head
            and re.fullmatch("[0-9a-f]{40}", before) and before != "0" * 40,
            "Expected an update to the existing main branch.")
    subprocess.run(["git", "merge-base", "--is-ancestor", before, head], check=True)
    old = package_version(before)
    if old == version:
        if before != BOOTSTRAP_PARENT or version != "0.6.4":
            return None
        if release_trailers(head) != {"Release-Now": "0.6.4"}:
            return None
        require(git("show", "-s", "--format=%P", head).decode().strip() == before,
                "The first automatic release must directly follow the prepared commit.")
        paths = set(git("diff", "--no-renames", "--name-only", "-z", before, head).decode().split("\0")[:-1])
        require(".github/workflows/release.yml" in paths and paths <= BOOTSTRAP_FILES,
                "Unexpected changes in the first automatic release.")
        return "", BOOTSTRAP_NOTES

    require(tuple(map(int, version.split("."))) > tuple(map(int, old.split("."))),
            "Cargo package version decreased.")
    trailers = release_trailers(head)
    require("Release-Now" not in trailers, "Release-Now is not valid for a version increase.")
    url = f'https://github.com/{os.environ["GITHUB_REPOSITORY"]}/compare/{before}...{head}'
    return trailers.get("Release-Tag", ""), f"Rasklad {version} for Windows x64.\n\n[View the release commit range]({url})"


def main():
    head = os.environ["GITHUB_SHA"]
    require(os.environ["GITHUB_REF"] == "refs/heads/main" and re.fullmatch("[0-9a-f]{40}", head)
            and git("rev-parse", "HEAD").decode().strip() == head, "Expected the exact main commit.")
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text(encoding="utf-8"))
    version = package_version(head)
    if os.environ["GITHUB_EVENT_NAME"] == "push":
        plan = for_push(event, head, version)
    else:
        require(os.environ["GITHUB_EVENT_NAME"] == "workflow_dispatch", "Unexpected release event.")
        inputs = event["inputs"]
        require(inputs["version"] == version, "Enter the version from Cargo.toml.")
        plan = inputs.get("tag", ""), inputs["notes"]

    with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as output:
        if plan is None:
            print("Cargo package version is unchanged. Skipping release.")
            print("release=false", file=output)
            return
        tag, notes = plan
        tag = tag or f"v{version}"
        require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", tag)
                and ".." not in tag and not tag.lower().endswith((".", ".lock")), "Invalid release tag.")
        git("check-ref-format", f"refs/tags/{tag}")
        require(notes.strip() and len(notes.encode()) <= 16384 and "\0" not in notes,
                "Provide nonempty release notes of at most 16 KiB.")
        print(f"release=true\nversion={version}\ntag={tag}", file=output)
        print(f"notes_json={json.dumps(notes)}", file=output)


if __name__ == "__main__":
    main()
