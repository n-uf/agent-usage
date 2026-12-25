#!/usr/bin/env python3
"""Fails on a tracked file that holds something shaped like a key, a person's path or an address.

    python3 -I -B scripts/leak-scan.py               scan the repository
    python3 -I -B scripts/leak-scan.py --self-test   try the rules on made-up samples
    python3 -I -B scripts/leak-scan.py --all         both, the self-test first

A finding is a file, a line and a rule. What was found is never printed: a log of a public run
must not repeat it.

Made-up values pass by their shape, not by a list of files: a key too short to be one
(`sk-sample-not-real`), an address at a reserved domain (`example.com`, `.test`), the home
folder of a placeholder name (`/Users/ann`).
"""

import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# for a copy of the tree without git: what .gitignore keeps out, and git's own folder
SKIPPED_FOLDERS = {".git", "target", "dist"}

# names that stand for nobody, as a home folder
PLACEHOLDERS = {"ann", "example", "me", "other", "runner", "someone", "user", "you"}
# reserved for examples and tests (RFC 2606, RFC 6761)
RESERVED_DOMAINS = ("example.com", "example.net", "example.org")
RESERVED_ENDINGS = (".test", ".example", ".invalid", ".localhost")

# a key starts where a word does
START = r"(?<![A-Za-z0-9_-])"

KEYS = [
    ("anthropic-key", START + r"sk-ant-[A-Za-z0-9_-]{32,}"),
    ("openai-key", START + r"sk-(?:(?:proj|svcacct|admin)-[A-Za-z0-9_-]{32,}|[A-Za-z0-9]{32,})"),
    ("github-token", START + r"(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{40,})"),
    ("google-api-key", START + r"AIza[A-Za-z0-9_-]{35}"),
    ("google-oauth-token", START + r"(?:ya29\.|1//0)[A-Za-z0-9_-]{30,}"),
    ("aws-access-key", START + r"(?:AKIA|ASIA)[A-Z0-9]{16}(?![A-Z0-9])"),
    ("slack-token", START + r"xox[abeoprs]-[A-Za-z0-9-]{20,}"),
    ("npm-token", START + r"npm_[A-Za-z0-9]{36}"),
    ("stripe-key", START + r"(?:sk|rk)_live_[A-Za-z0-9]{20,}"),
    ("jwt", START + r"eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}"),
    ("private-key", r"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----"),
]
KEYS = [(rule, re.compile(pattern)) for rule, pattern in KEYS]

# the name of a home folder: not after a longer path's part, as in a web address's /home/
HOME_PATHS = [
    re.compile(r"(?<![A-Za-z0-9_}-])/(?:Users|home)/([A-Za-z0-9._-]+)"),
    re.compile(r"(?<![A-Za-z0-9])[A-Za-z]:(?:\\{1,2}|/)Users(?:\\{1,2}|/)([A-Za-z0-9._-]+)"),
    # a path written as one name, as a transcript folder is
    re.compile(r"(?<![A-Za-z0-9])-Users-([A-Za-z0-9_]+)-"),
]
# macOS's per-user temporary folder
USER_TEMP = re.compile(r"/var/folders/[A-Za-z0-9_+]{2}/[A-Za-z0-9_+]{20,}")

ADDRESS = re.compile(r"[A-Za-z0-9._%+-]+@((?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,})")


def reserved(domain):
    domain = domain.lower()
    return any(
        domain == d or domain.endswith("." + d) for d in RESERVED_DOMAINS
    ) or domain.endswith(RESERVED_ENDINGS)


def rules_broken(line):
    """The rules one line breaks, each once."""
    broken = [rule for rule, pattern in KEYS if pattern.search(line)]
    names = (m.group(1).rstrip(".").lower() for p in HOME_PATHS for m in p.finditer(line))
    if any(name and name not in PLACEHOLDERS for name in names) or USER_TEMP.search(line):
        broken.append("personal-path")
    for m in ADDRESS.finditer(line):
        # `git@host:owner/name` is a remote, not somebody's address
        remote = m.group(0).startswith("git@") and line[m.end() : m.end() + 1] == ":"
        if not remote and not reserved(m.group(1)):
            broken.append("email-address")
            break
    return broken


def tracked_files():
    """What git tracks here; without git, every file but the built ones."""
    if os.path.exists(os.path.join(ROOT, ".git")):
        listed = subprocess.run(
            ["git", "-C", ROOT, "ls-files", "-z"], check=True, capture_output=True
        ).stdout
        return [os.fsdecode(name) for name in listed.split(b"\0") if name]
    found = []
    for folder, folders, files in os.walk(ROOT):
        folders[:] = [f for f in folders if f not in SKIPPED_FOLDERS]
        found += [os.path.relpath(os.path.join(folder, f), ROOT) for f in files]
    return sorted(found)


def scan():
    names = tracked_files()
    if not names:
        print("leak-scan: no file to scan", file=sys.stderr)
        return 2
    findings = 0
    for name in names:
        path = os.path.join(ROOT, name)
        # the name itself, and where a link points, are published too
        texts = [(0, name)]
        if os.path.islink(path):
            texts.append((0, os.readlink(path)))
        elif os.path.isfile(path):
            with open(path, "rb") as file:
                content = file.read().decode("utf-8", errors="replace")
            texts += enumerate(content.split("\n"), start=1)
        for number, text in texts:
            for rule in rules_broken(text):
                findings += 1
                print(f"{name}:{number}: {rule}", file=sys.stderr)
    if findings:
        print(f"leak-scan: {findings} finding(s) in {len(names)} files", file=sys.stderr)
        return 1
    print(f"leak-scan: {len(names)} files, nothing found")
    return 0


def self_test():
    # put together here, so that this file holds none of them
    a = "a1B2" * 12
    at = "@"
    caught = {
        "anthropic-key": ["sk-" + "ant-oat01-" + a, "KEY=sk-" + "ant-api03-" + a + "-_x"],
        "openai-key": ["sk-" + a, '"sk-' + "proj-" + a + '"'],
        "github-token": ["gh" + "p_" + a, "github_" + "pat_" + a],
        "google-api-key": ["AI" + "za" + a[:35]],
        "google-oauth-token": ["ya" + "29." + a, "1/" + "/0" + a],
        "aws-access-key": ["AK" + "IA" + "ABCD1234EFGH5678"],
        "slack-token": ["xox" + "b-" + a],
        "npm-token": ["np" + "m_" + a[:36]],
        "stripe-key": ["sk_" + "live_" + a],
        "jwt": ["ey" + "J" + a + ".ey" + "J" + a + "." + a],
        "private-key": ["-----BEGIN " + "PRIVATE KEY-----", "-----BEGIN OPENSSH " + "PRIVATE KEY-----"],
        "personal-path": [
            "/Us" + "ers/jdoe/code",
            '"/ho' + 'me/jdoe"',
            "file:///Us" + "ers/jdoe/x",
            "C:\\\\Us" + "ers\\\\jdoe",
            "-Us" + "ers-jdoe-code",
            "-Us" + "ers-j_doe-code",
            "/var/fol" + "ders/ab/" + "c" * 30 + "/T/x",
        ],
        "email-address": [
            "jane.doe" + at + "mail.co",
            "Jane" + at + "example.com.evil.io",
            "git" + at + "host.io is mine",
        ],
    }
    passed = [
        "sk-sample-token-not-real",
        "sk-ant-oat01-sample",
        "sk-Sample0Token-NotReal",
        "a-task-runner-with-a-long-hyphenated-name-and-more-words",
        "/Users/ann/.local/bin/claude",
        "/home/other",
        "C:\\\\Users\\\\ann",
        '"/Users/"; do',
        "/tmp/nuf-home/x",
        "https://docs.invalid/home/start",
        "ann@example.com Ann@Example.com a@mail.example.org b@host.test",
        "git@github.com:n-uf/agent-usage.git",
        "actions/checkout@v4.2.2 cargo@1.100.1",
        "-----BEGIN CERTIFICATE-----",
    ]
    wrong = [
        f"{rule}: sample {i} is not caught"
        for rule, samples in caught.items()
        for i, sample in enumerate(samples)
        if rule not in rules_broken(sample)
    ]
    wrong += [
        f"{rules_broken(sample)}: harmless sample {i} is caught"
        for i, sample in enumerate(passed)
        if rules_broken(sample)
    ]
    wrong += [f"{rule}: has no sample" for rule, _ in KEYS if rule not in caught]
    for line in wrong:
        print(f"leak-scan self-test: {line}", file=sys.stderr)
    if wrong:
        return 1
    total = sum(map(len, caught.values()))
    print(f"leak-scan self-test: {total} caught and {len(passed)} passed, as they should")
    return 0


def main(arguments):
    if arguments == []:
        return scan()
    if arguments == ["--self-test"]:
        return self_test()
    if arguments == ["--all"]:
        return self_test() or scan()
    print("usage: leak-scan.py [--self-test | --all]", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
