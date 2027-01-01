"""Compare two builds against local-only fixtures. Set MIHOMO_BINARY to a real core."""
import http.server
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import threading
import time

from integration import Fixture, PROXY_KEYS


def measure(binary, url, expected, env):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / "app"
        root.mkdir()
        request = json.dumps({"action": "add", "args": ["test", url]})
        start = time.perf_counter()
        run = subprocess.run([binary, "--root", root, "worker"], env=env, input=request,
                             text=True, capture_output=True, timeout=25)
        elapsed = (time.perf_counter() - start) * 1000
        assert json.loads(run.stdout)["ok"] == bool(expected), run.stdout
        state = root / "runtime/mvp/state.json"
        if expected:
            assert len(json.loads(state.read_text())["subscriptions"][0]["nodes"]) == expected
        else:
            assert not state.exists()
        return elapsed


def main(before, after, repeats=12):
    repeats = int(repeats)
    if repeats < 1:
        raise ValueError("repeats must be positive")
    env = {k: v for k, v in os.environ.items() if k not in PROXY_KEYS}
    assert Path(env["MIHOMO_BINARY"]).is_file()
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        for count in (1, 300, 0):
            nodes = [dict(name=f"node-{n}", type="http", server="127.0.0.1", port=server.server_port)
                     for n in range(count)]
            Fixture.sources["/bench"] = json.dumps({"proxies": nodes}).encode()
            url = f"http://127.0.0.1:{server.server_port}/bench"
            samples = {before: [], after: []}
            for i in range(repeats if count else 3):
                for binary in ((before, after) if i % 2 == 0 else (after, before)):
                    samples[binary].append(measure(binary, url, count, env))
            for binary, times in samples.items():
                print(f"{Path(binary).name} nodes={count} n={len(times)} "
                      f"median={statistics.median(times):.1f}ms max={max(times):.1f}ms", flush=True)
        server.shutdown()


if __name__ == "__main__":
    main(*sys.argv[1:])
