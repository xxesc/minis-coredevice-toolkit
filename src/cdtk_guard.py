#!/usr/bin/env python3
"""cdtk_guard — fail-closed gate for irreversible CDTK operations.

CDTK talks to a real device: uninstalling an app, deleting sandbox files,
killing a process or rewriting the home screen cannot be undone from here.
Every such subcommand is refused unless the caller explicitly sets

    CDTK_CONFIRM=yes

on the command line, i.e. after a human said yes. Nothing is "asked and then
assumed": without the variable the command exits with status 9 and does
nothing at all.

On Minis the agent asks the user with a confirmation card first, then runs
the command with CDTK_CONFIRM=yes. On a plain terminal the user types it
themselves, which is the deliberate act of consent.

Gated commands
    cdtk-install  uninstall
    cdtk-fs       app rm / media rm
    cdtk-proc     signal kill|term|<9|15>
    cdtk-springboard  apply

Everything else (list, info, install, ls, pull, push, tap, ...) is untouched.
"""
import os
import sys

DANGEROUS = {
    "cdtk-install": {"uninstall"},
    "cdtk-fs": {"rm"},
    "cdtk-proc": {"signal:kill", "signal:term"},
    "cdtk-springboard": {"apply"},
}

SIGNAL_ALIASES = {"kill", "term", "9", "15", "sigkill", "sigterm"}


def describe(script, argv):
    """Human-readable form of the intercepted command."""
    sub = argv[0] if argv else ""
    if script == "cdtk-proc" and sub == "signal" and len(argv) > 2:
        return f"cdtk-proc signal {argv[2]} {argv[1]}"
    if script == "cdtk-fs" and len(argv) > 1 and argv[1] == "rm":
        return f"cdtk-fs {argv[0]} rm {' '.join(argv[2:4])}".rstrip()
    return f"{script} {' '.join(argv[:4])}".rstrip()


def is_dangerous(script, argv):
    rules = DANGEROUS.get(script)
    if not rules:
        return False
    if script == "cdtk-proc" and len(argv) >= 3 and argv[0] == "signal":
        # cdtk-proc 容忍 `signal <signal> <target>` 反序写法（normalize_signal_args），
        # guard 必须两种顺序都认，否则反序 + -y 就能绕过 CDTK_CONFIRM 闸门。
        toks = (argv[1].lstrip("-").lower(), argv[2].lstrip("-").lower())
        return any(f"signal:{t}" in rules or t in SIGNAL_ALIASES for t in toks)
    if script == "cdtk-fs":
        return len(argv) >= 2 and argv[1] == "rm"
    return bool(argv) and argv[0] in rules


def enforce(script, argv):
    """Exit 9 unless this is a harmless command or CDTK_CONFIRM=yes is set."""
    if not is_dangerous(script, argv):
        return
    if os.environ.get("CDTK_CONFIRM", "").strip().lower() == "yes":
        return
    what = describe(script, argv)
    print(
        "\n🛑 Blocked (not confirmed):\n"
        f"   action: {what}\n"
        "   This is irreversible. Get a human's approval first, then rerun\n"
        f"   with:  CDTK_CONFIRM=yes {what}\n",
        file=sys.stderr,
    )
    sys.exit(9)
