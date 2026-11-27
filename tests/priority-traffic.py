#!/usr/bin/env python3
"""Exercise the release daemon and CLI against TCP traffic in fresh namespaces."""
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/release"
SYSTEM_STATE = Path("/var/lib/network-booster")
SYSTEM_SOCKET = Path("/run/network-booster/control.sock")


def run(*args, **kwargs):
    return subprocess.check_output(args, text=True, **kwargs)


def cli(*args, path=SYSTEM_SOCKET):
    return json.loads(run(BIN / "booster-cli", "--json", *args,
                          env={**os.environ, "BOOSTER_SOCKET": str(path)}))


def wait_for(check, timeout=40):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(0.25)
    raise AssertionError(f"Timed out waiting for {check.__name__}")


@contextmanager
def process(*args):
    with subprocess.Popen(args, stdout=subprocess.DEVNULL) as child:
        try:
            yield child
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
                    raise


def counter(minor):
    classes = json.loads(run("tc", "-s", "-j", "class", "show", "dev", "lo"))
    return sum(c.get("bytes", c.get("stats", {}).get("bytes", 0))
               for c in classes if c["handle"].endswith(f":{minor}"))


def tcp_sender(port):
    with socket.create_connection(("127.0.0.1", int(port))) as conn:
        while True:
            conn.sendall(bytes(4096))
            time.sleep(0.001)


def trial():
    run("ip", "link", "set", "lo", "up")
    original = json.loads(run("tc", "-j", "qdisc", "show", "dev", "lo"))
    for path in ("/var/lib", "/run"):
        run("mount", "-t", "tmpfs", "tmpfs", path)
    SYSTEM_STATE.mkdir(mode=0o700)
    SYSTEM_SOCKET.parent.mkdir(mode=0o750)

    with tempfile.TemporaryDirectory(prefix="booster-traffic-") as directory:
        sender = Path(directory) / "mumble"
        shutil.copy2(sys.executable, sender)
        with socket.create_server(("127.0.0.1", 0)) as listener:
            port = listener.getsockname()[1]
        server = (
            "import socket, sys;"
            "s=socket.create_server(('127.0.0.1', int(sys.argv[1])));"
            "print('ready', flush=True);"
            "c,_=s.accept();"
            "exec('while c.recv(65536): pass')"
        )
        with subprocess.Popen([sys.executable, "-c", server, str(port)],
                              stdout=subprocess.PIPE, text=True) as receiver:
            try:
                assert receiver.stdout.readline().strip() == "ready"
                with process(sender, __file__, "--send", str(port)) as source:
                    with process(BIN / "booster-daemon") as daemon:
                        def system_ready():
                            assert daemon.poll() is None, "system daemon exited"
                            return SYSTEM_SOCKET.is_socket()
                        wait_for(system_ready)
                        assert cli("status")["backend"] == "system_monitor"
                        cli("configure", "--interface", "lo", "--upload-kbit", "4000",
                            "--cooldown", "2")
                        cli("mode", "automatic")

                        def automatic_high():
                            status = cli("status")
                            if status["backend"] != "optimizing":
                                if "unavailable" in status["shaping"]:
                                    raise AssertionError(status["shaping"])
                                return None
                            apps = cli("apps")
                            return next((app for app in apps
                                         if source.pid in app["pids"] and
                                         app["effective"] == "high"), None)

                        app = wait_for(automatic_high)
                        initial_high = counter("10")
                        wait_for(lambda: counter("10") > initial_high)
                        cli("priority", app["id"], "low")
                        cli("mode", "manual")
                        initial_low = counter("30")
                        wait_for(lambda: counter("30") > initial_low)
                        assert cli("status")["backend"] == "optimizing"
                        assert next(item for item in cli("apps") if item["id"] == app["id"])["effective"] == "low"
                        cli("disable")
                        assert cli("status")["backend"] == "system_monitor"
                        assert json.loads(run("tc", "-j", "qdisc", "show", "dev", "lo")) == original
                        assert not (SYSTEM_STATE / "queue.json").exists()
                        run("tc", "qdisc", "add", "dev", "lo", "root", "handle", "1:",
                            "tbf", "rate", "4mbit", "burst", "16kb", "latency", "100ms")
                        foreign = json.loads(run("tc", "-j", "qdisc", "show", "dev", "lo"))
                        assert cli("status")["backend"] == "system_monitor"
                        try:
                            cli("mode", "automatic")
                        except subprocess.CalledProcessError:
                            assert cli("status")["mode"] == "disabled"
                        else:
                            raise AssertionError("Changing mode succeeded over a foreign queue")
                        assert json.loads(run("tc", "-j", "qdisc", "show", "dev", "lo")) == foreign
                        run("tc", "qdisc", "del", "dev", "lo", "root", "handle", "1:")
                    assert daemon.returncode == 0
                    with process(BIN / "booster-daemon"):
                        wait_for(SYSTEM_SOCKET.is_socket)
                        status = cli("status")
                        assert status["mode"] == "disabled"
                        assert status["settings"]["upload_kbit"] == 4000
                        saved = json.loads((SYSTEM_STATE / "settings.json").read_text())
                        assert saved["preferences"][app["id"]] == "low"
                    private = Path(directory) / "desktop"
                    with process(BIN / "booster-daemon", "--session", private):
                        private_socket = private / "control.sock"
                        wait_for(private_socket.is_socket)
                        assert cli("mode", "automatic", path=private_socket)["backend"] == "desktop_monitor"
                        assert json.loads(run("tc", "-j", "qdisc", "show", "dev", "lo")) == original
            finally:
                receiver.terminate()
    print("Automatic High and Manual Low carried TCP bytes. Network rollback, preference persistence, and desktop monitoring passed.")


if __name__ == "__main__":
    if len(sys.argv) == 1:
        namespaces = [os.readlink(f"/proc/self/ns/{kind}") for kind in ("mnt", "net")]
        sys.exit(subprocess.call([
            "unshare", "--user", "--map-root-user", "--mount", "--propagation", "private",
            "--net", "--pid", "--fork", "--mount-proc", "--",
            sys.executable, __file__, "--isolated", *namespaces,
        ]))
    if len(sys.argv) == 3 and sys.argv[1] == "--send":
        tcp_sender(sys.argv[2])
    elif len(sys.argv) == 4 and sys.argv[1] == "--isolated":
        if os.getpid() != 1:
            sys.exit("A fresh PID namespace is required.")
        for kind, previous in zip(("mnt", "net"), sys.argv[2:]):
            if os.readlink(f"/proc/self/ns/{kind}") == previous:
                sys.exit(f"A fresh {kind} namespace is required.")
        if [link["ifname"] for link in json.loads(run("ip", "-j", "link", "show"))] != ["lo"]:
            sys.exit("The network namespace must contain only loopback.")
        trial()
    else:
        sys.exit("Run the test without arguments to create isolated namespaces.")
