#!/usr/bin/python3
"""PostUp hook for cdtk-wg0: allow relayed connections back into the interface.

Inserts one rule tagged "cdtk-input" at the top of the system INPUT chain, only if
the tag is not there yet. Needed when the INPUT policy is drop; harmless otherwise.
"""
import json
import subprocess

chain = subprocess.check_output(["nft", "-j", "list", "chain", "ip", "filter", "INPUT"], text=True)
if "cdtk-input" not in chain:
    subprocess.run([
        "nft", "insert", "rule", "ip", "filter", "INPUT",
        "iifname", "cdtk-wg0", "ip", "daddr", "10.7.0.1",
        "tcp", "dport", "{", "49152,", "62078-65535", "}",
        "counter", "accept", "comment", "\"cdtk-input\"",
    ], check=True)
