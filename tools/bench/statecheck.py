#!/usr/bin/env python3
"""Save-state round trips: does a game look the same after a save and a load as it did when it was saved?

  statecheck.py [CASES] --host desktop|android [--case NAME ...] [--generations N] [--gap S]

For each case (statecheck.json beside this script by default): boot the device, launch the game by bundle ID, run its
steps into gameplay, take four screenshots `gap` seconds apart (the most the game changes by itself over a gap: the
noise floor), save a state, stop, start from the state (on Android, load it into the running device) and screenshot
again once frames flow. Each further generation saves the loaded session and loads that state, so a state saved from a
loaded session is checked too (a load that forgets what the bridge keeps loses it only on the second save).

A frame passes when the share of pixels that changed between the shot at the save and the shot after the load is within
the noise floor (twice the largest share that changed over `gap` seconds of play, plus `slack`); a scene noisier than
`max-noise` (a loading screen, a camera cut) is inconclusive rather than a pass. A GL restore that loses textures,
programs or framebuffers changes most of the screen. The engine runs with LT_STATE_GL_LOG=1, and a GL error, a dropped
object, an incomplete framebuffer or a refused state in its log fails the case too.

Devices come from WORK/devices.json as for bench.py (firmware id -> record), or a case names its "record". Results:
OUT/statecheck.json, the shots (NAME-g0-a.png noise start, -s save, -g1 after the first load, ...) and each
session's engine log. Images are compared through ffmpeg (no Python image library needed).

Environment as bench.py: LT_BENCH_WORK, LT_BENCH_LIGHTTOUCH, ANDROID_SERIAL, LT_PKG.
"""
import argparse, json, os, re, shlex, subprocess, sys, threading, time, queue
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench  # noqa: E402

HERE = Path(__file__).resolve().parent
# Engine log lines that fail a case: what the GL restore reports when it couldn't bring something back.
LOG_FAILURES = re.compile(r"\[gles\] snapshot: (GL error|.*dropped|.*restored incomplete|.*truncated|.*incompatible|"
                          r"cannot recreate|.*exists but was not saved)|save state failed|load.*failed", re.I)


class Desktop(bench.Desktop):
    """bench.Desktop, started from a state when given one, with the save events kept."""

    def __init__(self, record, out, tag, load_state=None, recover=False):
        self.out, self.saved, self.frames_seen, self.record = out, queue.Queue(), 0, record
        cmd = shlex.split(bench.LIGHTTOUCH) + ["run", record, "--control", "--no-audio"]
        if load_state:
            cmd += ["--load-state", load_state]
        if recover:
            cmd += ["--recover"]
        self.log_path = out / f"{tag}.log"
        self.log = open(self.log_path, "w")
        env = dict(os.environ, LT_STATE_GL_LOG="1")
        self.p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log, text=True,
                                  bufsize=1, env=env)
        self.frames, self.results, self.status, self.exited = [], queue.Queue(), {}, None
        self.recording = False
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for line in self.p.stdout:
            try:
                e = json.loads(line)
            except ValueError:
                continue
            kind = e.get("event")
            if kind == "frame":
                self.frames_seen += 1
            elif kind == "guest_result":
                self.results.put(e)
            elif kind == "status":
                self.status = e
            elif kind == "exit":
                self.exited = e
            elif kind in ("state_saved", "state_failed"):
                self.saved.put(e)

    def save(self, name, timeout=300):
        self.send({"cmd": "save_state", "name": name})
        try:
            e = self.saved.get(timeout=timeout)
        except queue.Empty:
            return None
        return e.get("state", {}).get("id") if e.get("event") == "state_saved" else None

    def wait_drawing(self, timeout=180):
        """Until the loaded guest runs: a first frame, or the status says so. (The display publishes a frame only when
        its content changes, so a still scene drawn the same as before the save publishes nothing more.)"""
        end = time.monotonic() + timeout
        while time.monotonic() < end and self.running():
            if self.frames_seen or self.status.get("state") == "running":
                time.sleep(2)
                return True
            time.sleep(0.5)
        return False

    def needs_recovery(self):
        return self.log_path.exists() and "Recover it to start it again" in self.log_path.read_text(errors="replace")

    def delete_state(self, state):
        bench.lt("delete-state", self.record, state)

    def shot(self, path):
        bmp = path.parent / (path.name + ".bmp")
        bmp.unlink(missing_ok=True)
        self.screenshot(path)
        end = time.monotonic() + 20
        while time.monotonic() < end and not (bmp.exists() and bmp.stat().st_size > 0):
            time.sleep(0.2)
        time.sleep(0.3)
        return bmp if bmp.exists() else None


class Android(bench.Android):
    """bench.Android with the app's save-state verbs."""

    def needs_recovery(self):
        return False

    def delete_state(self, state):
        self.adb("shell", "run-as", bench.PKG, "rm", "-rf", f"files/library/records/{self.record}/states/{state}")

    def __init__(self, record, out, tag):
        # the engine reads files/debug-env at start (debug builds); stop() empties it again
        bench.Android.adb("shell", "run-as", bench.PKG, "sh", "-c", "'echo LT_STATE_GL_LOG=1 > files/debug-env'")
        super().__init__(record, out)
        self.log_path = out / f"{tag}.log"

    def stop(self):
        ok = super().stop()
        bench.Android.adb("shell", "run-as", bench.PKG, "sh", "-c", "': > files/debug-env'")
        return ok

    def job_idle(self, timeout=600):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if self.cmd("statejob") == "idle":
                return True
            time.sleep(2)
        return False

    def states(self):
        line = self.cmd("states")
        return [] if line in ("none", "error: no answer") else [s.split(" ")[0] for s in line.split(";") if s]

    def save(self, name, timeout=600):
        before = set(self.states())
        self.cmd("savestate")
        time.sleep(2)
        self.job_idle(timeout)
        new = [s for s in self.states() if s not in before]
        return new[0] if new else None

    def load(self, state, timeout=600):
        if not self.cmd("loadstate", state).startswith("ok"):
            return False
        time.sleep(2)
        return self.job_idle(timeout)

    def wait_drawing(self, timeout=180):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if self.cmd("status").startswith("state=running"):
                time.sleep(3)
                return True
            time.sleep(2)
        return False

    def shot(self, path):
        self.screenshot(path)
        png = path.parent / (path.name + ".png")
        return png if png.exists() and png.stat().st_size else None

    def save_log(self):
        """The engine logs: a load starts a new engine process, which moves the last one's log to engine.prev.log."""
        logs = b"".join(self.adb("exec-out", "run-as", bench.PKG, "cat", f"files/logs/{name}", binary=True)
                        for name in ("engine.prev.log", "engine.log"))
        with open(self.log_path, "ab") as f:
            f.write(logs)


# ---- images --------------------------------------------------------------------------------------------------

def pixels(path, width=320):
    """RGB bytes of an image scaled to `width` (aspect kept), and its size."""
    probe = subprocess.run(["ffmpeg", "-v", "error", "-i", str(path), "-vf", f"scale={width}:-2", "-f", "rawvideo",
                            "-pix_fmt", "rgb24", "-"], capture_output=True)
    if probe.returncode:
        sys.exit(f"ffmpeg can't read {path}: {probe.stderr.decode()[-300:]}")
    data = probe.stdout
    return data, width, len(data) // (3 * width)


def changed(a, b, threshold=40):
    """The share of pixels whose largest channel difference passes `threshold`, and the mean difference."""
    pa, wa, ha = pixels(a)
    pb, wb, hb = pixels(b)
    if (wa, ha) != (wb, hb):
        return 1.0, 255.0
    n = wa * ha
    moved, total = 0, 0
    for i in range(0, 3 * n, 3):
        d = max(abs(pa[i] - pb[i]), abs(pa[i + 1] - pb[i + 1]), abs(pa[i + 2] - pb[i + 2]))
        total += d
        moved += d > threshold
    return moved / n, total / n


def png(path):
    """A PNG beside a screenshot, for viewing."""
    out = path.with_suffix(".png")
    if path.suffix != ".png":
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-i", str(path), str(out)])
    return out


# ---- a case --------------------------------------------------------------------------------------------------

def run_steps(s, steps):
    """[x, y] taps, [x0, y0, x1, y1, ms] swipes, pauses in seconds, and {"repeat": N, "steps": [...]}."""
    for step in steps:
        if isinstance(step, dict):
            for _ in range(step["repeat"]):
                run_steps(s, step["steps"])
        elif isinstance(step, (int, float)):
            time.sleep(step)
        elif len(step) == 2:
            s.tap(*step)
        elif len(step) == 5:
            s.swipe(*step)


def launch(s, case):
    bench.home(s)
    bench.unlock(s, 4)
    for attempt in range(4):
        if s.guest(bench.GUEST_LAUNCH_APP, case["bundle"], timeout=20) is not None:
            break
        bench.home(s); time.sleep(5 * 2 ** attempt); bench.unlock(s, 4)
    started = time.monotonic()
    while time.monotonic() - started < 60 and bench.frontmost(s) != case["bundle"]:
        time.sleep(1)
    if bench.frontmost(s) != case["bundle"]:
        return False
    run_steps(s, case.get("steps", []))
    time.sleep(max(0, case.get("settle", 30) - (time.monotonic() - started)))
    return True


def in_front(s, bundle, tries=5):
    """Whether the game is still the frontmost app (a game that quit would compare its home screen with itself).
    None while the guest agent doesn't answer yet (right after a load)."""
    for _ in range(tries):
        front = bench.frontmost(s)
        if front:
            return front == bundle
        time.sleep(3)
    return None


def session(host, record, out, tag, state=None):
    if host == "desktop":
        return Desktop(record, out, tag, state)
    return Android(record, out, tag)


def log_failures(s):
    if isinstance(s, Android):
        s.save_log()
    text = s.log_path.read_text(errors="replace") if s.log_path.exists() else ""
    return sorted({m.group(0) for m in LOG_FAILURES.finditer(text)})


def check(args, case, record, out):
    name = case["name"]
    gap, r = args.gap, {"case": name, "record": record, "generations": []}

    def stop(s, g):
        """Stop a session; one iOS doesn't shut down cleanly after a load fails the case (and leaves the device
        needing recovery)."""
        if not s.stop():
            r.setdefault("log", []).append(f"unclean stop of session {g}")

    bench.log(f"{name}: boot {record}")
    s = session(args.host, record, out, f"{name}-g0")
    home = bench.wait_for_home(s)
    if not home and s.needs_recovery():   # a previous run left it unclean: recover once
        s.stop(); bench.log(f"{name}: recovering {record}")
        s = Desktop(record, out, f"{name}-g0", recover=True)
        home = bench.wait_for_home(s)
    if not home:
        r["status"] = "no home screen"; s.stop(); return r
    if not launch(s, case):
        r["status"] = "launch failed"; s.stop(); return r
    # The noise floor: the most the scene changes by itself over `gap`, from three consecutive gaps (a camera that
    # sways can be calm for one of them).
    shots = []
    for k in ("a", "b", "c", "s"):
        if shots:
            time.sleep(gap)
        shots.append(s.shot(out / f"{name}-g0-{k}"))
    a, shot = shots[0], shots[-1]
    if in_front(s, case["bundle"]) is False:
        r["status"] = f"quit before the save (front: {bench.frontmost(s)})"; stop(s, 0); return r
    noise = max((changed(x, y) for x, y in zip(shots, shots[1:])), key=lambda c: c[0])
    r["noise"] = round(noise[0], 4)
    limit = 2 * noise[0] + args.slack
    state = s.save(f"statecheck {name} 1")
    saved = [state] if state else []
    r["log"] = log_failures(s)
    if not state:
        r["status"] = "save failed"; s.stop(); return r
    if args.host == "desktop":
        stop(s, 0)
    for g in range(1, args.generations + 1):
        bench.log(f"{name}: load {state} (generation {g})")
        if args.host == "desktop":
            s = session(args.host, record, out, f"{name}-g{g}", state)
        elif not s.load(state):
            r["status"] = f"load {g} failed"; break
        if not s.wait_drawing():
            r["status"] = f"load {g}: no frames"; r["log"] += log_failures(s); s.stop(); break
        time.sleep(gap)
        if isinstance(s, Android):
            r.setdefault("status_lines", []).append(s.cmd("status"))
        after = s.shot(out / f"{name}-g{g}")
        front = in_front(s, case["bundle"])
        if front is False:
            r.setdefault("log", []).append(f"generation {g}: the game is not in front ({bench.frontmost(s)})")
        elif front is None:
            r.setdefault("notes", []).append(f"generation {g}: the guest agent didn't answer which app is in front")
        moved, mean = changed(shot, after)
        r["generations"].append({"changed": round(moved, 4), "mean_diff": round(mean, 1), "pass": moved <= limit})
        bench.log(f"{name}: generation {g}: {moved:.1%} changed (limit {limit:.1%}, noise {noise[0]:.1%})")
        png(after)
        shot = after
        if g < args.generations:
            state = s.save(f"statecheck {name} {g + 1}")
            saved += [state] if state else []
            if not state:
                r["status"] = f"save {g + 1} failed"; r["log"] += log_failures(s); s.stop(); break
        r["log"] += log_failures(s)
        if args.host == "desktop" or g == args.generations:
            stop(s, g)
    png(a); png(out / f"{name}-g0-s.bmp" if args.host == "desktop" else out / f"{name}-g0-s.png")
    if not args.keep_states:   # a state is a few hundred MB; reruns would pile them up
        for st in saved:
            s.delete_state(st)
    r["log"] = sorted(set(r["log"]))
    passed = r["generations"] and all(x["pass"] for x in r["generations"]) and not r["log"]
    # A scene that changes this much on its own (a loading screen, a camera cut) can hide a broken restore.
    r.setdefault("status", "FAIL" if not passed else "inconclusive (noisy scene)" if r["noise"] > args.max_noise
                 else "ok")
    return r


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("cases", nargs="?", default=str(HERE / "statecheck.json"))
    ap.add_argument("--host", choices=("desktop", "android"), default="desktop")
    ap.add_argument("--case", action="append", help="only these cases (by name)")
    ap.add_argument("--generations", type=int, default=2)
    ap.add_argument("--gap", type=float, default=3.0, help="seconds between the noise shots, and load to shot")
    ap.add_argument("--slack", type=float, default=0.03, help="share of pixels allowed past twice the noise")
    ap.add_argument("--keep-states", action="store_true", help="keep the states each case saves (deleted by default)")
    ap.add_argument("--max-noise", type=float, default=0.25, help="noisier scenes are inconclusive, not passes")
    ap.add_argument("--out", type=Path, default=bench.WORK / "statecheck" / time.strftime("%Y%m%d-%H%M%S"))
    args = ap.parse_args()
    cases = json.loads(Path(args.cases).read_text())["cases"]
    games = {g["bundle"]: g for g in bench.load_matrix(HERE / "matrix.json")["games"]}
    known = bench.devices()
    args.out.mkdir(parents=True, exist_ok=True)
    results = []
    for case in cases:
        if args.case and case["name"] not in args.case:
            continue
        record = case.get("record") or known.get(case.get("firmware", ""), {}).get("record")
        if not record:
            bench.log(f"{case['name']}: no device for {case.get('firmware')} in {bench.DEVICES}; skipped")
            continue
        game = games.get(case["bundle"])
        if game and "steps" not in case:   # the bench matrix's way into the game on this firmware
            case = {"settle": game["settle"], "steps": bench.steps_for(game, case.get("firmware", "")), **case}
        r = check(args, case, record, args.out)
        bench.log(f"{case['name']}: {r['status']}" + (f" ({'; '.join(r['log'])})" if r.get("log") else ""))
        results.append(r)
        (args.out / "statecheck.json").write_text(json.dumps(results, indent=1))
    print(f"\n| case | noise | changed after each load | status |\n| --- | --- | --- | --- |")
    for r in results:
        gens = ", ".join(f"{g['changed']:.1%}" for g in r["generations"]) or "-"
        print(f"| {r['case']} | {r.get('noise', 0):.1%} | {gens} | {r['status']} |")
    sys.exit(0 if results and all(r["status"] == "ok" for r in results) else 1)


if __name__ == "__main__":
    main()
