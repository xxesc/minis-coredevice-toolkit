#!/usr/bin/python3
"""PreDown hook for cdtk-wg0: remove every INPUT rule tagged "cdtk-input"."""
import json
import subprocess

chain = subprocess.check_output(["nft", "-j", "list", "chain", "ip", "filter", "INPUT"], text=True)
for item in json.loads(chain)["nftables"]:
    rule = item.get("rule")
    if rule and "cdtk-input" in json.dumps(rule):
        subprocess.run(["nft", "delete", "rule", "ip", "filter", "INPUT", "handle", str(rule["handle"])], check=True)
