"""Measure local Harness startup and warm /api/info latency in an empty home."""
import http.client
import json
import os
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.parse import urlsplit

binary = Path(sys.argv[1] if len(sys.argv) > 1 else "target/release/harness").resolve()
startup, requests = [], []
for _ in range(10):
    with tempfile.TemporaryDirectory() as home:
        start = time.perf_counter()
        with subprocess.Popen(
            [binary, "--desktop"], stdout=subprocess.PIPE, cwd=home,
            env={"HOME": home, "PATH": os.environ["PATH"]},
        ) as server:
            try:
                ready = json.loads(server.stdout.readline())
                address = urlsplit(ready["url"])
                conn = http.client.HTTPConnection(address.hostname, address.port, timeout=5)
                headers = {"Authorization": "Bearer " + ready["token"], "Origin": "app://harness"}
                for n in range(11):
                    begin = time.perf_counter()
                    conn.request("GET", "/api/info", headers=headers)
                    response = conn.getresponse()
                    response.read()
                    if response.status != 200:
                        raise RuntimeError(response.status)
                    if n == 0:
                        startup.append(1000 * (time.perf_counter() - start))
                    else:
                        requests.append(1000 * (time.perf_counter() - begin))
                conn.close()
            finally:
                server.send_signal(signal.SIGINT)
                try:
                    server.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    server.kill()

print(f"Startup to first response (10 launches): first {startup[0]:.2f} ms, median {statistics.median(startup):.2f} ms")
print(f"Warm /api/info (100 requests): P95 {sorted(requests)[94]:.2f} ms")
