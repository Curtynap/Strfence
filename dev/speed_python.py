"""Compare calls of the Python package with the usual plain Python.

Each string is used once, because Python keeps its UTF-8 form after the first use. Figures
are per call and the lowest of five rounds: instructions on macOS, nanoseconds elsewhere.
Plain Python does less: its JSON can end inside an escape, and it chunks by characters.
"""

import argparse
import ctypes
import json
import os
import sys
import time


LIMIT = 256
TEXTS = {"ASCII": "hello world ", "accented": "Grüße an alle im Büro, ",
         "Chinese": "世界的文章和消息", "emoji": "sounds good 👍 see you, "}
SIZES = (20, 200, 1000, 4000, 100_000)


def counter():
    """Return a unit, and a function that reads the instructions of this process or the clock."""
    if sys.platform != "darwin":
        return "ns", time.perf_counter_ns
    usage = (ctypes.c_uint64 * 64)()
    read = ctypes.CDLL(None).proc_pid_rusage

    def instructions():
        if read(os.getpid(), 4, ctypes.byref(usage)):
            raise OSError("proc_pid_rusage failed")
        return usage[31]

    return "instructions", instructions


def cost(now, call, words, size):
    calls = min(4000, 4_000_000 // size)
    start = (words * (size // len(words) + 1))[:size - 1]
    rounds = []
    for _ in range(5):
        texts = [start + chr(97 + i % 26) for i in range(calls)]
        before = now()
        for text in texts:
            call(text)
        rounds.append((now() - before) / calls)
    return min(rounds)


def cut(text):
    return text.encode()[:LIMIT].decode("utf-8", "ignore")


def cut_and_close(text):
    text = cut(text)
    return text + "\n```" if text.count("```") % 2 else text


def operations(strfence):
    """Return the call of the package and the plain Python for each operation."""
    return {
        "truncate": (lambda text: strfence.truncate(text, LIMIT).text, cut),
        "JSON": (lambda text: strfence.json.clamp_json(text, LIMIT).text,
                 lambda text: cut(json.dumps(text, ensure_ascii=False))),
        "chunk": (lambda text: list(strfence.chunk(text, LIMIT)),
                  lambda text: [text[i:i + LIMIT] for i in range(0, len(text), LIMIT)]),
        "Markdown": (lambda text: strfence.markdown.clamp_markdown(text, LIMIT).text, cut_and_close),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--site", required=True, metavar="DIR",
                        help="Where the package is, for example from pip install --target DIR.")
    sys.path.insert(0, parser.parse_args().site)
    import strfence

    unit, now = counter()
    print(f"| Operation | Text | Characters | strfence, {unit} | Plain Python, {unit} |")
    print("| --- | --- | ---: | ---: | ---: |")
    for operation, calls in operations(strfence).items():
        for kind, words in TEXTS.items():
            for size in SIZES:
                package, plain = (cost(now, call, words, size) for call in calls)
                print(f"| {operation} | {kind} | {size:,} | {package:,.0f} | {plain:,.0f} |")


if __name__ == "__main__":
    main()
