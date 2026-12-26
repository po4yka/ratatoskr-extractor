"""The part of tools/check-browser-unit.sh that runs inside the container.

It installs the worker as deploy/README.md says, with a broker without authentication, and checks
what only a real unit can show: Chromium starts with its own sandbox under the hardening, a page
with JavaScript renders, the extractor can read the result, the kernel refuses what the worker may
not reach, and the unit stops cleanly.
"""

import glob
import json
import os
import socket
import subprocess
import sys
import threading
import time
import uuid

UNIT = "ratatoskr-browser-worker"
USER = "ratatoskr-browser-worker"
BLOBS = "/mnt/nvme/ratatoskr/blobs/ratatoskr-extractor-browser-worker"
LOG = "/mnt/nvme/ratatoskr/logs/browser-worker.log"
# A public address that nobody uses. It belongs to a second network namespace here.
WEB = "198.51.99.1"
SENTENCE = "written by JavaScript"
PAGE = f"""<!doctype html><title>t</title><div id="root"></div>
<script>document.getElementById('root').textContent = ['written', 'by', 'JavaScript'].join(' ')</script>"""


def run(*command, check=True):
    result = subprocess.run(command, capture_output=True, text=True)
    if check and result.returncode != 0:
        fail(f"{' '.join(command)}: {result.stdout}{result.stderr}")
    return result.stdout.strip()


def fail(message):
    print(f"FAILED: {message}", file=sys.stderr)
    if os.path.exists(LOG):
        print(open(LOG).read()[-4000:], file=sys.stderr)
    print(run("journalctl", "-u", UNIT, "-n", "30", "--no-pager", check=False), file=sys.stderr)
    sys.exit(1)


def expect(condition, message):
    if not condition:
        fail(message)
    print(f"ok: {message}")


def wait(condition, message, seconds=30):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if condition():
            print(f"ok: {message}")
            return
        time.sleep(0.2)
    fail(f"not within {seconds} s: {message}")


class Bus:
    """As much of the NATS protocol as this check needs."""

    def __init__(self):
        self.socket = socket.create_connection(("127.0.0.1", 4222), timeout=60)
        self.input = self.socket.makefile("rb")
        self.socket.sendall(b'CONNECT {"verbose":false}\r\nSUB evt.> 1\r\nSUB reply 2\r\n')

    def publish(self, subject, payload, reply=""):
        body = json.dumps(payload).encode()
        self.socket.sendall(f"PUB {subject} {reply} {len(body)}\r\n".encode() + body + b"\r\n")

    def next(self):
        while True:
            line = self.input.readline().split()
            if not line:
                fail("the broker closed the connection")
            if line[0] == b"PING":
                self.socket.sendall(b"PONG\r\n")
            elif line[0] == b"MSG":
                body = self.input.read(int(line[-1]) + 2)
                return line[1].decode(), json.loads(body)

    def stream(self, name, subject):
        request = {"name": name, "subjects": [subject], "storage": "memory", "retention": "limits"}
        self.publish(f"$JS.API.STREAM.CREATE.{name}", request, "reply")
        _, answer = self.next()
        if "error" in answer:
            fail(f"stream {name}: {answer['error']}")

    def render(self, url):
        render_id = str(uuid.uuid4())
        self.publish(
            "cmd.content.render.requested.v1",
            {
                "render_id": render_id,
                "operation_id": str(uuid.uuid4()),
                "correlation_id": "operation:check",
                "tenant_user_id": str(uuid.uuid4()),
                "url": url,
                "budgets": {
                    "navigation_timeout_ms": 15000,
                    "total_timeout_ms": 45000,
                    "max_dom_bytes": 1000000,
                },
            },
        )
        while True:
            subject, event = self.next()
            if subject.startswith("evt.content.render.") and event["render_id"] == render_id:
                return subject, event


def install():
    for group in ("ratatoskr", "ratatoskr-extractor"):
        run("groupadd", "--system", group)
    for user, group in ((USER, USER), ("ratatoskr-extractor", None)):
        run(
            "useradd", "--system", "--no-create-home", "--shell", "/usr/sbin/nologin",
            *(("--user-group",) if group else ("--gid", "ratatoskr-extractor")), user,
        )
    run("install", "-d", "-m", "0750", "-o", "root", "-g", "ratatoskr", "/etc/ratatoskr")
    run("install", "-d", "-m", "0770", "-o", "root", "-g", "ratatoskr", os.path.dirname(LOG))
    run("install", "-d", "-m", "2750", "-o", USER, "-g", "ratatoskr-extractor", BLOBS)
    run("install", "-m", "0640", "-o", "root", "-g", USER, "/dev/null",
        "/etc/ratatoskr/extractor-browser-worker.nkey")
    run("install", "-m", "0755", f"/artifact/{UNIT}", f"/usr/local/bin/{UNIT}")
    run("install", "-m", "0644", f"/deploy/nftables/{UNIT}.nft", "/etc/ratatoskr/browser-worker.nft")
    run("install", "-m", "0644", f"/deploy/systemd/{UNIT}.service", "/etc/systemd/system/")
    # The example, but with the development broker. A binary in the environment replaces Chromium.
    replaced = ("BROWSER_NKEY_SEED_PATH=", "BROWSER_PROVISION_TOPOLOGY=")
    lines = open("/deploy/systemd/browser-worker.conf.example").read().splitlines()
    lines = [line for line in lines if not line.startswith(replaced)]
    lines.append("BROWSER_PROVISION_TOPOLOGY=true")
    if os.environ.get("CHECK_CHROME_BIN"):
        lines.append(f"BROWSER_CHROME_BIN={os.environ['CHECK_CHROME_BIN']}")
    with open("/etc/ratatoskr/browser-worker.conf", "w") as config:
        config.write("\n".join(lines) + "\n")
    os.chmod("/etc/ratatoskr/browser-worker.conf", 0o640)


def start_web():
    """A web server on a public address, in a network namespace of its own."""
    run("ip", "netns", "add", "web")
    run("ip", "link", "add", "toweb", "type", "veth", "peer", "name", "eth0", "netns", "web")
    run("ip", "addr", "add", "198.51.99.2/24", "dev", "toweb")
    run("ip", "link", "set", "toweb", "up")
    run("ip", "-n", "web", "addr", "add", f"{WEB}/24", "dev", "eth0")
    run("ip", "-n", "web", "addr", "add", "192.168.77.1/24", "dev", "eth0")
    run("ip", "-n", "web", "link", "set", "eth0", "up")
    run("ip", "addr", "add", "192.168.77.2/24", "dev", "toweb")
    os.makedirs("/tmp/web", exist_ok=True)
    with open("/tmp/web/index.html", "w") as page:
        page.write(PAGE)
    subprocess.Popen(
        ["ip", "netns", "exec", "web", "python3", "-m", "http.server", "80", "-b", "0.0.0.0", "-d", "/tmp/web"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )


def reaches(address, port, user=None):
    program = f"import socket; socket.create_connection(({address!r}, {port}), timeout=3)"
    command = ["python3", "-I", "-c", program]
    if user:
        command = ["setpriv", f"--reuid={user}", f"--regid={user}", "--clear-groups", *command]
    return subprocess.run(command, capture_output=True).returncode == 0


def listen(address, port):
    server = socket.create_server((address, port))
    threading.Thread(target=lambda: [server.accept() for _ in iter(int, 1)], daemon=True).start()


def check_firewall():
    listen("127.0.0.1", 5432)
    listen("0.0.0.0", 9088)
    forbidden = [
        ("127.0.0.1", 5432, "a database on loopback"),
        ("127.0.0.1", 9088, "an operator listener"),
        ("192.168.77.2", 9088, "a service on the address of the host"),
        ("192.168.77.1", 80, "a computer of the home network"),
    ]
    for address, port, name in forbidden:
        expect(reaches(address, port), f"root reaches {name}")
        expect(not reaches(address, port, USER), f"the worker does not reach {name}")
    expect(reaches("127.0.0.1", 4222, USER), "the worker reaches the broker")
    expect(reaches(WEB, 80, USER), "the worker reaches a public address")


def check_sandbox():
    """Chromium keeps its zygote processes, from which it makes the renderers, in namespaces."""
    worker = run("systemctl", "show", "-p", "MainPID", "--value", UNIT)
    zygotes = []
    for path in glob.glob("/proc/[0-9]*/cmdline"):
        try:
            command = open(path, "rb").read().split(b"\0")
            namespace = os.readlink(os.path.dirname(path) + "/ns/net")
        except OSError:
            continue
        expect_no = [part for part in command if part.startswith((b"--no-sandbox", b"--disable-setuid"))]
        if expect_no:
            fail(f"Chromium runs with {expect_no}")
        if b"--type=zygote" in b" ".join(command):
            zygotes.append(namespace)
    outer = os.readlink(f"/proc/{worker}/ns/net")
    expect(zygotes, "Chromium runs")
    expect(any(namespace != outer for namespace in zygotes), "the sandbox of Chromium is on")


def main():
    wait(lambda: run("systemctl", "is-system-running", check=False) in ("running", "degraded"),
         "systemd is up")
    subprocess.Popen(["nats-server", "--jetstream", "--store_dir", "/tmp/nats", "-a", "127.0.0.1"],
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    install()
    start_web()
    wait(lambda: reaches("127.0.0.1", 4222) and reaches(WEB, 80), "the broker and the web are up")
    bus = Bus()
    bus.stream("ratatoskr_commands", "cmd.>")
    bus.stream("ratatoskr_events", "evt.>")

    run("systemctl", "daemon-reload")
    run("systemctl", "start", UNIT)
    waiting = "waits for render jobs"
    wait(lambda: os.path.exists(LOG) and waiting in open(LOG).read(), "the worker is ready")
    check_sandbox()
    check_firewall()

    subject, event = bus.render(f"http://{WEB}/")
    expect(subject.endswith("render.completed.v1"), f"a public page renders: {event}")
    digest = event["dom"]["digest"]["hex"]
    files = [name for name in glob.glob(f"{BLOBS}/**", recursive=True) if digest in name.replace("/", "")]
    expect(len(files) == 1, "the DOM is stored")
    dom = run("setpriv", "--reuid=ratatoskr-extractor", "--regid=ratatoskr-extractor",
              "--clear-groups", "cat", files[0])
    expect(SENTENCE in dom, "the extractor reads the text that JavaScript wrote")
    for url in ("http://127.0.0.1/", "http://192.168.77.1/"):
        subject, event = bus.render(url)
        expect(event.get("class") == "policy_blocked", f"{url} is blocked by the policy")

    run("systemctl", "stop", UNIT)
    result = run("systemctl", "show", "-p", "Result,ExecMainStatus", UNIT)
    expect("Result=success" in result and "ExecMainStatus=0" in result, "the unit stops cleanly")
    # systemd has killed the last ones, and they end a moment later.
    wait(lambda: run("pgrep", "-u", USER, check=False) == "", "nothing of the worker stays", 5)


main()
