"""Runs a test262 subset on Genesis's JavaScript engine and adds up the
results by directory.

    python -I js/tools/test262.py <runner exe> <test262 dir> <out dir> [subdir ...]

<runner exe> is js/examples/test262.rs built (cargo build --release
--example test262). Subdirectories are relative to <test262 dir>/test
(default: language and built-ins). The runner is restarted after a crash
or a test that hangs (the test counts as a failure). Writes results.txt
(one line a test) and summary.txt to <out dir>.
"""

import os
import subprocess
import sys
import threading
import time
from collections import defaultdict

HANG_SECONDS = 15
JOBS = int(os.environ.get("TEST262_JOBS", "6"))


def collect(root, subdirs):
    tests = []
    for sub in subdirs:
        base = os.path.join(root, "test", sub)
        for dirpath, _, files in os.walk(base):
            for f in sorted(files):
                if f.endswith(".js") and "_FIXTURE" not in f:
                    rel = os.path.relpath(os.path.join(dirpath, f), root).replace("\\", "/")
                    tests.append(rel)
    tests.sort()
    return tests


def run(exe, root, list_path, tests):
    results = {}
    start = 0
    while start < len(tests):
        proc = subprocess.Popen([exe, root, list_path, str(start)], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, encoding="utf-8", errors="replace")
        current = [None, time.time()]

        def watchdog():
            while proc.poll() is None:
                if current[0] is not None and time.time() - current[1] > HANG_SECONDS:
                    proc.kill()
                    return
                time.sleep(1)

        threading.Thread(target=watchdog, daemon=True).start()
        last_index = start - 1
        for line in proc.stdout:
            line = line.rstrip("\n")
            if line.startswith("RUN "):
                _, idx, rel = line.split(" ", 2)
                current[0] = rel
                current[1] = time.time()
                last_index = int(idx)
            elif line.startswith(("PASS ", "FAIL ", "SKIP ")):
                kind, rest = line.split(" ", 1)
                rel = rest.split(":", 1)[0]
                why = rest.split(":", 1)[1].strip() if ":" in rest else ""
                results[rel] = (kind, why)
                current[0] = None
        proc.wait()
        if current[0] is not None:
            results[current[0]] = ("FAIL", "crashed or hung")
            print("crash/hang:", current[0], flush=True)
            start = last_index + 1
        else:
            break
        if last_index < start - 1:
            break
    return results


def main():
    exe, root, out = sys.argv[1], sys.argv[2], sys.argv[3]
    subdirs = sys.argv[4:] or ["language", "built-ins"]
    os.makedirs(out, exist_ok=True)
    tests = collect(root, subdirs)
    print(len(tests), "tests", flush=True)
    # Several runners at once, each on every JOBS-th test.
    results = {}
    lock = threading.Lock()

    def worker(n):
        part = tests[n::JOBS]
        list_path = os.path.join(out, f"list{n}.txt")
        with open(list_path, "w", encoding="utf-8") as f:
            f.write("\n".join(part))
        got = run(exe, root, list_path, part)
        with lock:
            results.update(got)

    threads = [threading.Thread(target=worker, args=(n,)) for n in range(JOBS)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    with open(os.path.join(out, "results.txt"), "w", encoding="utf-8") as f:
        for rel in tests:
            kind, why = results.get(rel, ("FAIL", "not run"))
            f.write(f"{kind} {rel} {why}\n")
    # By directory: test/<area>/<dir>.
    groups = defaultdict(lambda: [0, 0, 0])
    for rel in tests:
        kind, _ = results.get(rel, ("FAIL", "not run"))
        parts = rel.split("/")
        key = "/".join(parts[1:3]) if len(parts) > 3 else "/".join(parts[1:2])
        g = groups[key]
        if kind == "PASS":
            g[0] += 1
        elif kind == "FAIL":
            g[1] += 1
        else:
            g[2] += 1
    lines = ["directory | passed | failed | skipped | pass rate (of run)", "---|---:|---:|---:|---:"]
    total = [0, 0, 0]
    for key in sorted(groups):
        p, f_, s = groups[key]
        total[0] += p
        total[1] += f_
        total[2] += s
        rate = 100.0 * p / (p + f_) if p + f_ else 0.0
        lines.append(f"{key} | {p} | {f_} | {s} | {rate:.1f}%")
    rate = 100.0 * total[0] / (total[0] + total[1]) if total[0] + total[1] else 0.0
    lines.append(f"**total** | {total[0]} | {total[1]} | {total[2]} | {rate:.1f}%")
    text = "\n".join(lines)
    with open(os.path.join(out, "summary.txt"), "w", encoding="utf-8") as f:
        f.write(text + "\n")
    print(text)


if __name__ == "__main__":
    main()
