# SPDX-License-Identifier: MPL-2.0
"""Whether this version still works together with a released one: every mix of old and new server, talker and listener
must carry voice in a channel and as a whisper.

    python packaging/compatibility.py <folder of the old version> <folder of the new one> <folder for its files>

The first two hold manpack-server and manpack-headless; the last must not exist yet. Takes about 40 seconds."""
import math
import pathlib
import queue
import struct
import subprocess
import sys
import threading
import time
import wave

PROGRAM = ".exe" if sys.platform == "win32" else ""
LOUD = 6000  # of the 9000 that the tone has
PORT = 24870


def write_tone(path):
    """Half a second, faded in and out"""
    rate, length, fade = 48000, 24000, 2400
    level = lambda n: 9000 * min(1, n / fade, (length - n) / fade)
    with wave.open(str(path), "wb") as file:
        file.setparams((1, 2, rate, 0, "NONE", None))
        file.writeframes(
            b"".join(struct.pack("<h", int(level(n) * math.sin(n / rate * 440 * 2 * math.pi))) for n in range(length))
        )


def peak(path):
    with wave.open(str(path)) as file:
        data = file.readframes(file.getnframes())
    return max(struct.unpack(f"<{len(data) // 2}h", data), default=0)


class App:
    def __init__(self, programs, port, folder):
        self.process = subprocess.Popen(
            [str(programs / f"manpack-headless{PROGRAM}"), f"127.0.0.1:{port}", str(folder)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8",
        )
        self.lines, self.seen = queue.Queue(), []
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.process.stdout:
            self.lines.put(line.rstrip())

    def wait_for(self, start, seconds=20):
        end = time.monotonic() + seconds
        while True:
            try:
                line = self.lines.get(timeout=max(0.01, end - time.monotonic()))
            except queue.Empty:
                raise RuntimeError(f"no {start!r}, only {self.seen}") from None
            self.seen.append(line)
            if line.startswith(start):
                return

    def ask(self, command):
        self.process.stdin.write(command + "\n")
        self.process.stdin.flush()
        self.wait_for("done " + command)


def try_together(server, talker, listener, port, folder, tone):
    """The peaks that the listener heard, and warnings"""
    (folder / "server").mkdir(parents=True)
    (folder / "server/manpack-server.toml").write_text(f'listen = "127.0.0.1:{port}"\nopen_port = false\n')
    running = []
    try:
        with open(folder / "server.log", "w") as log:
            command = [str(server / f"manpack-server{PROGRAM}"), str(folder / "server")]
            running.append(subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT))
        time.sleep(2)
        apps = []
        for programs, name in ((talker, "Talker"), (listener, "Listener")):
            apps.append(App(programs, port, folder / name))
            running.append(apps[-1].process)
        for app in apps:
            app.wait_for("online")
        time.sleep(1.5)
        talker, listener = apps
        peaks = []
        for play in ("play", "play whisper"):
            if play != "play":
                # Into another channel, so that it cannot be the normal voice that arrives
                talker.ask("join arma")
                time.sleep(0.5)
                talker.ask('whisper "Listener"')
                time.sleep(0.5)
            heard = folder / f"{play}.wav".replace(" ", "-")
            listener.ask("record")
            talker.ask(f"{play} {tone}")
            time.sleep(0.4)
            listener.ask(f"stop {heard}")
            peaks.append(peak(heard))
        return peaks, [line for app in apps for line in app.seen if "arning" in line]
    finally:
        for process in reversed(running):
            process.kill()
            process.wait()


def main():
    old, new, work = (pathlib.Path(argument).resolve() for argument in sys.argv[1:4])
    work.mkdir(parents=True)
    tone = work / "tone.wav"
    write_tone(tone)
    versions, failed, port = {"old": old, "new": new}, 0, PORT
    for server in versions:
        for talker, listener in (("old", "new"), ("new", "old"), ("new", "new")):
            port += 1
            folder = work / f"{server}-{talker}-{listener}"
            try:
                peaks, warnings = try_together(
                    versions[server], versions[talker], versions[listener], port, folder, tone
                )
                fine = min(peaks) > LOUD and not warnings
                result = f"channel {peaks[0]}, whisper {peaks[1]} {warnings or ''}"
            except (OSError, RuntimeError) as error:
                fine, result = False, error
            failed += not fine
            print(f"{'ok    ' if fine else 'FAILED'} server {server}, talker {talker}, listener {listener}: {result}",
                  flush=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
