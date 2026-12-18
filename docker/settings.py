"""Persistent, allowlisted node defaults and gated proxy for the optional BDK wallet."""
import hashlib
import http.client
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

NODE_DEFAULTS = {"maxOutbound": 16, "maxInbound": 200, "mempoolSize": 300, "logLevel": "info"}
DEFAULTS = {**NODE_DEFAULTS, "walletEnabled": False}
LIMITS = {"maxOutbound": (1, 128), "maxInbound": (0, 1000), "mempoolSize": (1, 16384)}
FLAGS = {"maxOutbound": "--max-outbound", "maxInbound": "--max-inbound",
         "mempoolSize": "--mempool-size-mb", "logLevel": "--log-level"}
MAX_WALLET_BODY = 256 * 1024


def validate(value):
    if not isinstance(value, dict) or set(value) != set(DEFAULTS):
        raise ValueError("Provide all supported settings.")
    for key, (low, high) in LIMITS.items():
        if type(value[key]) is not int or not low <= value[key] <= high:
            raise ValueError(f"{key} must be a whole number from {low} to {high}.")
    if value["logLevel"] not in ("error", "warn", "info", "debug", "trace", "off"):
        raise ValueError("Choose a supported log level.")
    if type(value["walletEnabled"]) is not bool:
        raise ValueError("walletEnabled must be true or false.")
    return dict(value)


def read_json(path, fallback):
    try:
        return json.loads(path.read_text())
    except FileNotFoundError:
        return fallback


def atomic_write(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temporary = tempfile.mkstemp(prefix=".settings-", dir=path.parent)
    try:
        with os.fdopen(fd, "w") as handle:
            json.dump(value, handle, sort_keys=True)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
        directory = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def revision(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def node_only(value):
    return {key: value[key] for key in FLAGS}


class Settings:
    def __init__(self, directory):
        self.directory = Path(directory)
        self._lock = threading.Lock()

    def saved(self):
        raw = read_json(self.directory / "settings.json", DEFAULTS)
        # Upgrade existing 4-key settings.json files from earlier app versions seamlessly.
        if isinstance(raw, dict) and set(raw) == set(NODE_DEFAULTS):
            raw = {**raw, "walletEnabled": False}
        return validate(raw)

    def snapshot(self):
        with self._lock:
            saved = self.saved()
            launched = read_json(self.directory / "launched.json", None)
            applied = launched["settings"] if launched else None
            restart_required = (
                applied is None
                or any(applied.get(key) != saved[key] for key in FLAGS)
            )
            return {
                "saved": saved,
                "defaults": DEFAULTS,
                "revision": revision(saved),
                "lastLaunched": applied,
                "launchedAt": launched["at"] if launched else None,
                "restartRequired": restart_required,
            }

    def save(self, value, expected_revision):
        with self._lock:
            value = validate(value)
            if expected_revision != revision(self.saved()):
                raise FileExistsError("Settings changed in another window. Reload settings before saving.")
            atomic_write(self.directory / "settings.json", value)
        return self.snapshot()

    def launch_args(self, args):
        saved = self.saved()
        # Explicit operator CLI flags win, just as they do over upstream conf.
        applied = node_only(saved)
        for key, flag in FLAGS.items():
            for i, arg in enumerate(args):
                if arg == flag:
                    if i + 1 >= len(args):
                        raise ValueError(f"{flag} needs a value.")
                    applied[key] = args[i + 1]
                elif arg.startswith(flag + "="):
                    applied[key] = arg.split("=", 1)[1]
            if key in LIMITS:
                applied[key] = int(applied[key])
        # Last-launched is deliberately not a claim that the node is healthy.
        atomic_write(self.directory / "launched.json", {"settings": applied, "at": int(time.time())})
        generated = [item for key, flag in FLAGS.items() for item in (flag, str(saved[key]))]
        return generated + list(args)


class WalletManager:
    """Supervises the localhost-only rbitcoin-wallet BDK process when enabled."""

    def __init__(self, settings_dir, binary=None, bind_host="127.0.0.1", bind_port=9334):
        self.settings_dir = Path(settings_dir)
        self.binary = binary or os.environ.get("WALLET_BIN", "/usr/local/bin/rbitcoin-wallet")
        self.bind_host = bind_host
        self.bind_port = int(bind_port)
        self._lock = threading.Lock()
        self._proc = None

    def _is_healthy(self):
        try:
            conn = http.client.HTTPConnection(self.bind_host, self.bind_port, timeout=1)
            conn.request("GET", "/health")
            resp = conn.getresponse()
            resp.read()
            conn.close()
            return resp.status == 200
        except OSError:
            return False

    def ensure_running(self, check_enabled=None):
        with self._lock:
            if check_enabled is not None and not check_enabled():
                raise PermissionError("Built-in on-chain wallet is disabled. Enable it in Settings.")
            if self._proc is not None and self._proc.poll() is None:
                return
            if not os.path.exists(self.binary):
                raise RuntimeError("Built-in wallet binary is not installed in this image.")
            wallet_dir = os.environ.get("WALLET_DIR", str(self.settings_dir / "wallet"))
            Path(wallet_dir).mkdir(parents=True, exist_ok=True)
            env = {
                **os.environ,
                "WALLET_BIND": f"{self.bind_host}:{self.bind_port}",
                "WALLET_DIR": wallet_dir,
            }
            self._proc = subprocess.Popen([self.binary], env=env)
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            if check_enabled is not None and not check_enabled():
                self.stop()
                raise PermissionError("Built-in on-chain wallet is disabled. Enable it in Settings.")
            if self._proc.poll() is not None:
                raise RuntimeError("Built-in wallet service exited during startup.")
            if self._is_healthy():
                return
            time.sleep(0.05)
        raise RuntimeError("Built-in wallet service did not become ready in time.")

    def stop(self):
        with self._lock:
            proc = self._proc
            self._proc = None
        if proc is None or proc.poll() is not None:
            return
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=2)

    def proxy(self, method, target_path, body=b"", content_type=None, check_enabled=None):
        self.ensure_running(check_enabled=check_enabled)
        conn = http.client.HTTPConnection(self.bind_host, self.bind_port, timeout=60)
        try:
            headers = {}
            if content_type:
                headers["Content-Type"] = content_type
            conn.request(method, target_path, body=body if body else None, headers=headers)
            resp = conn.getresponse()
            data = resp.read()
            return resp.status, data, resp.getheader("Content-Type", "application/json")
        finally:
            conn.close()


def host_gateways(route_file=Path("/proc/net/route")):
    """Umbrel 2's native app gateway connects from the Docker bridge host."""
    addresses = set()
    try:
        lines = route_file.read_text().splitlines()[1:]
    except OSError:
        return addresses
    for line in lines:
        fields = line.split()
        try:
            if (len(fields) >= 8 and fields[1] == "00000000" and fields[7] == "00000000"
                    and int(fields[3], 16) & 3 == 3 and len(fields[2]) == 8):
                address = socket.inet_ntoa(bytes.fromhex(fields[2])[::-1])
                if address != "0.0.0.0":
                    addresses.add(address)
        except (ValueError, OSError):
            continue
    return addresses


class SourceGuard:
    """Trust the TCP peer and nginx's overwritten source header, not user headers."""
    def __init__(self, web_host, proxy_hosts, resolve=None, host_sources=lambda: set()):
        self.web_host = web_host
        self.proxy_hosts = proxy_hosts
        self.resolve = resolve or (lambda host: {row[4][0] for row in socket.getaddrinfo(host, None, socket.AF_INET)})
        self.host_sources = host_sources
        self.expires = 0
        self.web = set()
        self.proxies = set()

    def allows(self, peer, forwarded):
        if time.monotonic() >= self.expires:
            def addresses(host):
                try:
                    return self.resolve(host)
                except OSError:
                    return set()
            self.web = addresses(self.web_host)
            self.proxies = self.host_sources().union(*(addresses(host) for host in self.proxy_hosts))
            self.expires = time.monotonic() + 5
        # Require the web peer and a known container proxy or native host gateway.
        return peer in self.web and forwarded in self.proxies


def handler_for(settings, source_guard=None, wallet_manager=None):
    class Handler(BaseHTTPRequestHandler):
        def setup(self):
            super().setup()
            self.connection.settimeout(65)

        def respond(self, status, value):
            body = json.dumps(value).encode()
            self.respond_raw(status, body, "application/json")

        def respond_raw(self, status, body, content_type):
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def _check_source(self):
            if source_guard and not source_guard.allows(self.client_address[0], self.headers.get("X-Dashboard-Client")):
                self.respond(403, {"error": "Open this dashboard through Umbrel."})
                return False
            return True

        def _check_csrf(self):
            try:
                origin = urlsplit(self.headers.get("Origin", ""))
            except ValueError:
                self.respond(403, {"error": "Invalid request origin."})
                return False
            # Browser writes must come through this same-origin dashboard.
            # No CORS support, and a custom header prevents form-based CSRF.
            if (origin.scheme not in ("http", "https") or origin.netloc != self.headers.get("Host")
                    or self.headers.get("X-Requested-With") != "rbitcoin-dashboard"
                    or self.headers.get("Sec-Fetch-Site", "same-origin") != "same-origin"):
                self.respond(403, {"error": "Save settings from the app dashboard."})
                return False
            return True

        def _handle_wallet(self, method):
            if not self._check_source():
                return
            if method != "GET" and not self._check_csrf():
                return
            try:
                saved = settings.saved()
            except (OSError, ValueError, KeyError, TypeError):
                return self.respond(500, {"error": "Cannot read saved settings."})
            if not saved.get("walletEnabled"):
                return self.respond(403, {"error": "Built-in on-chain wallet is disabled. Enable it in Settings."})
            if wallet_manager is None:
                return self.respond(503, {"error": "Built-in wallet service is unavailable."})

            body = b""
            content_type = None
            if method != "GET":
                raw_len = self.headers.get("Content-Length", "0")
                try:
                    length = int(raw_len)
                except ValueError:
                    return self.respond(400, {"error": "Invalid Content-Length."})
                if length < 0 or length > MAX_WALLET_BODY:
                    return self.respond(413, {"error": "Wallet request is too large."})
                if length > 0:
                    ct = self.headers.get("Content-Type", "").split(";", 1)[0].strip()
                    if ct != "application/json":
                        return self.respond(415, {"error": "JSON is required."})
                    content_type = "application/json"
                    body = self.rfile.read(length)

            target_path = self.path[len("/wallet"):] or "/"
            def is_enabled():
                try:
                    return bool(settings.saved().get("walletEnabled"))
                except (OSError, ValueError, KeyError, TypeError):
                    return False
            try:
                status, data, resp_ct = wallet_manager.proxy(
                    method, target_path, body=body, content_type=content_type, check_enabled=is_enabled
                )
                self.respond_raw(status, data, resp_ct)
            except PermissionError as error:
                self.respond(403, {"error": str(error)})
            except (OSError, RuntimeError) as error:
                self.respond(503, {"error": str(error)})

        def do_GET(self):
            if self.path == "/wallet" or self.path.startswith("/wallet/"):
                return self._handle_wallet("GET")
            if not self._check_source():
                return
            if self.path != "/settings":
                return self.respond(404, {"error": "Not found"})
            try:
                self.respond(200, settings.snapshot())
            except (OSError, ValueError, KeyError, TypeError):
                self.respond(500, {"error": "Cannot read saved settings. Check the settings service logs and settings.json."})

        def do_POST(self):
            if self.path == "/wallet" or self.path.startswith("/wallet/"):
                return self._handle_wallet("POST")
            if not self._check_source():
                return
            self.respond(404, {"error": "Not found"})

        def do_DELETE(self):
            if self.path == "/wallet" or self.path.startswith("/wallet/"):
                return self._handle_wallet("DELETE")
            if not self._check_source():
                return
            self.respond(404, {"error": "Not found"})

        def do_PUT(self):
            if self.path == "/wallet" or self.path.startswith("/wallet/"):
                return self._handle_wallet("PUT")
            if not self._check_source():
                return
            if self.path != "/settings":
                return self.respond(404, {"error": "Not found"})
            if not self._check_csrf():
                return
            if self.headers.get("Content-Type", "").split(";", 1)[0] != "application/json":
                return self.respond(415, {"error": "JSON is required."})
            try:
                length = int(self.headers.get("Content-Length", "0"))
                if not 0 < length <= 4096:
                    return self.respond(413, {"error": "Settings request is too large or empty."})
                value = json.loads(self.rfile.read(length))
                if not isinstance(value, dict) or set(value) != {"settings", "revision"}:
                    raise ValueError("Provide settings and their revision.")
                snapshot = settings.save(value["settings"], value["revision"])
                if wallet_manager is not None:
                    if snapshot["saved"]["walletEnabled"]:
                        try:
                            wallet_manager.ensure_running()
                        except RuntimeError:
                            pass
                    else:
                        wallet_manager.stop()
                self.respond(200, snapshot)
            except FileExistsError as error:
                self.respond(409, {"error": str(error)})
            except (ValueError, TypeError) as error:
                self.respond(400, {"error": str(error)})
            except OSError:
                self.respond(500, {"error": "Settings could not be saved. Check storage permissions and free space."})
    return Handler


if __name__ == "__main__":
    settings_dir = os.environ.get("SETTINGS_DIR", "/settings")
    settings = Settings(settings_dir)
    if sys.argv[1:2] == ["serve"]:
        proxy_hosts = os.environ.get("APP_PROXY_HOSTS", "app_proxy_rbitcoin-node,rbitcoin-node_app_proxy_1,rbitcoin-node-app_proxy-1").split(",")
        guard = SourceGuard(os.environ.get("WEB_HOST", "rbitcoin-node_web_1"), proxy_hosts,
                            host_sources=host_gateways)
        wallet_manager = WalletManager(settings_dir)
        try:
            if settings.saved().get("walletEnabled"):
                wallet_manager.ensure_running()
        except Exception as exc:
            print(f"warning: wallet preload failed: {exc}", file=sys.stderr)

        server = ThreadingHTTPServer(("0.0.0.0", 9333), handler_for(settings, guard, wallet_manager))

        def shutdown_handler(_signum, _frame):
            wallet_manager.stop()
            threading.Thread(target=server.shutdown, daemon=True).start()

        signal.signal(signal.SIGTERM, shutdown_handler)
        signal.signal(signal.SIGINT, shutdown_handler)
        try:
            server.serve_forever()
        finally:
            wallet_manager.stop()
    else:
        args = settings.launch_args(sys.argv[1:])
        os.execvp("rbitcoin-node", ["rbitcoin-node", *args])
