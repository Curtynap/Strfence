#!/usr/bin/env python3
"""A plugin in Python. Try: echo hi | strfence --plugin ./shout.py shout"""
import json
import sys

COMMANDS = [{
    "name": "shout",
    "summary": "Turn text into capitals.",
    "description": "Turn text into capital letters, and repeat it if asked.",
    "args": [{"name": "times", "type": "count", "min": 1, "max": 10, "default": 1,
              "help": "How often to repeat the text."}],
    "fields": [{"name": "text", "type": "text", "help": "The text in capitals."}],
    "prints": "text",
    "examples": [{"text": "hi ", "args": {"times": 2}, "result": {"text": "HI HI "}}],
}]

sys.stdin.reconfigure(encoding="utf-8")
sys.stdout.reconfigure(encoding="utf-8")
for line in sys.stdin:
    request = json.loads(line)
    answer = {"id": request["id"]}
    if request.get("describe"):
        answer.update(interface=1, commands=COMMANDS)
    else:
        answer["result"] = {"text": request["text"].upper() * request["args"]["times"]}
    print(json.dumps(answer), flush=True)
