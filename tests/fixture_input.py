"""Remote-side input fuse for the offline, same-Mac --wrapper test; not installed.

Claude really runs in a PTY. Forward output unchanged. The only accepted input is an
exact pasted path just allocated by this fixture's own SSH connection, or an explicit
Ctrl+C used to quit. In particular, a broken wrapper cannot ask native Claude to read
the real macOS pasteboard, even once, or submit a prompt. No test path is synthesized.
"""
import errno
import fcntl
import os
from pathlib import Path
import pty
import re
import select
import signal
import sys
import termios
import tty


def allowed(root, connection):
    frames = [b'\x03']
    log = root/'uploads'
    for row in log.read_bytes().splitlines() if log.exists() else []:
        conn, _, path = row.partition(b'\t')
        if conn == connection and re.fullmatch(rb'/tmp/cc-clip\.[A-Za-z0-9]{10}', path):
            frames.append(b'\x1b[200~' + path + b'/image.png\x1b[201~')
    return frames


def write_all(fd, data):
    while data:
        data = data[os.write(fd, data):]


def main(root, command):
    conn = os.environ['SSH_CONNECTION']
    port = conn.split()[1]
    if not port.isascii() or not port.isdecimal():
        raise ValueError('invalid fixture port')
    size = fcntl.ioctl(0, termios.TIOCGWINSZ, bytes(8))
    original = termios.tcgetattr(0)
    pid, master = pty.fork()
    if pid == 0:
        try:
            fcntl.ioctl(0, termios.TIOCSWINSZ, size)
            os.execv(command[0], command)
        finally:
            os._exit(127)
    with (root/('input-' + port)).open('xb', buffering=0) as audit:
        try:
            tty.setraw(0)
            pending = b''
            while True:
                readable, _, _ = select.select([master, 0], [], [])
                if master in readable:
                    try:
                        data = os.read(master, 65536)
                    except OSError as err:
                        if err.errno != errno.EIO:
                            raise
                        break
                    if not data:
                        break
                    write_all(1, data)
                if 0 in readable:
                    data = os.read(0, 4096)
                    if not data:
                        break
                    audit.write(data)  # record original input, including rejected keys
                    pending += data
                    frames = allowed(root, conn.encode('ascii'))
                    while pending:
                        frame = next((f for f in frames if pending.startswith(f)), None)
                        if frame is None:
                            if any(f.startswith(pending) for f in frames):
                                break  # fragmented frame; forward nothing yet
                            raise ValueError(f'blocked unexpected input before native Claude: {pending!r}')
                        write_all(master, pending[:len(frame)])  # actual input, never synthesized
                        pending = pending[len(frame):]
        except BaseException:
            os.kill(pid, signal.SIGKILL)  # only our own unreaped child
            raise
        finally:
            os.close(master)
            termios.tcsetattr(0, termios.TCSANOW, original)
            _, status = os.waitpid(pid, 0)
    return os.waitstatus_to_exitcode(status)


if __name__ == '__main__':
    sys.exit(main(Path(sys.argv[1]), sys.argv[2:]))
