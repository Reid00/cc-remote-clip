"""macOS: real fish first prompt -> Ghostty +ssh -> installed backend -> local sshd.
No GUI, external host, CLAUDE invocation or clipboard access. Run with
CC_CLIP_TEST_BIN=/absolute/path/to/cc-remote-clip python3 -I tests/ghostty_ssh.py.
The separate loopback.py --wrapper fixture checks actual image attachment.
"""
import contextlib
import importlib.util
import os
from pathlib import Path
import pty
import re
import select
import shutil
import signal
import struct
import subprocess as sp
import tempfile
import termios
import time
import fcntl

spec = importlib.util.spec_from_file_location('cc_test', Path(__file__).with_name('loopback.py'))
loop = importlib.util.module_from_spec(spec)
spec.loader.exec_module(loop)


def read_terminal(fd):
    chunk = os.read(fd, 8192)
    if b'\x1b[6n' in chunk: os.write(fd, b'\x1b[1;1R')
    if b'\x1b[0c' in chunk: os.write(fd, b'\x1b[?1;2c')
    return chunk


def until(fd, buf, needle, timeout=12):
    end = time.monotonic() + timeout
    while needle not in buf:
        wait = end - time.monotonic()
        if wait <= 0 or not select.select([fd], [], [], wait)[0]:
            raise AssertionError(f'test terminal did not reach {needle!r}; tail={buf[-500:]!r}')
        chunk = read_terminal(fd)
        assert chunk, f'terminal closed before {needle!r}: {buf[-500:]!r}'
        buf.extend(chunk)
    del buf[:buf.index(needle) + len(needle)]


def smoke(d):
    tool = Path(os.environ['CC_CLIP_TEST_BIN']).resolve(strict=True)
    fish = shutil.which('fish'); app = Path('/Applications/Ghostty.app/Contents')
    assert fish and (app/'MacOS/ghostty').is_file(), 'local fish and Ghostty 1.4+ required'
    for name in ('home','bin','tmp'): (d/name).mkdir(mode=0o700)
    for name in ('client','host'):
        sp.run(['/usr/bin/ssh-keygen','-q','-t','ed25519','-C','fixture','-N','','-f',d/name],check=True,timeout=8)
    home = d/'home'; cfg = home/'.config'; (cfg/'fish').mkdir(parents=True)
    (cfg/'fish/config.fish').write_text('set -g fish_greeting\nfunction fish_prompt; printf "fixture-local> "; end\n')
    env = dict(HOME=str(home), CFFIXED_USER_HOME=str(home), PATH='/usr/bin:/bin:/usr/sbin:/sbin',
               XDG_CONFIG_HOME=str(cfg), XDG_CACHE_HOME=str(home/'.cache'), XDG_DATA_HOME=str(home/'.data'),
               XDG_DATA_DIRS=str(app/'Resources/ghostty/shell-integration'), TMPDIR=str(d/'tmp'),
               LANG='en_US.UTF-8',TERM='xterm-256color', TERM_PROGRAM='ghostty',
               GHOSTTY_BIN_DIR=str(app/'MacOS'),GHOSTTY_SHELL_FEATURES='ssh-env,ssh-terminfo')
    # Install hooks only in this temporary home. Waiting for a sentinel in a
    # disposable fish process must not accidentally start a second daemon.
    sp.run([tool],env=env,stdin=sp.DEVNULL,capture_output=True,check=True,timeout=10)
    try:
        loop.wait_for(lambda: sp.run([tool,'status'], env=env,
                                     stdout=sp.DEVNULL, stderr=sp.DEVNULL, timeout=2).returncode == 0,
                      'service in disposable HOME')
        with loop.loopback(d,interactive_shell=True) as accept:
            # Ghostty may do a terminfo probe/upload before the interactive login.
            # Both use the bounded local server, with a remote policy that rejects
            # preflight commands. Do not let terminfo change the host user's database.
            gate=d/'session'
            source=gate.read_text().replace('  exec /bin/sh -c "$SSH_ORIGINAL_COMMAND"', '  exit 1')
            gate.write_text(source)
            pid,fd=pty.fork()
            if not pid:
                os.chdir(home);fcntl.ioctl(0,termios.TIOCSWINSZ,struct.pack('HHHH',32,120,0,0))
                os.execve(fish,[fish,'-i'],env)
            buf=bytearray()
            try:
                until(fd,buf,b'fixture-local>')
                # Confirm fish's VENDOR function is still active, not our previous one.
                os.write(fd,b"functions ssh | string match -q '*GHOSTTY_BIN_DIR/ghostty*+ssh*'; and printf '%s%s\\n' VENDOR _OK\r")
                until(fd,buf,b'VENDOR_OK');until(fd,buf,b'fixture-local>')
                os.write(fd,('ssh -F '+str(d/'ssh_config')+' fixture; printf "%s%s\\n" BACK _LOCAL\r').encode())
                accept();
                # With no cache, +ssh needs a noninteractive terminfo probe. A failed
                # install is allowed by Ghostty and must not prevent the wrapped login.
                end=time.monotonic()+15
                while not (d/'masters').exists() and time.monotonic()<end:
                    try: accept(timeout=.15)
                    except TimeoutError: pass
                    except OSError as e:
                        if 'timed out' not in str(e): raise
                until(fd,buf,b'[cc-remote-clip] Image paste enabled for this SSH session.');until(fd,buf,b'remote-fixture>')
                os.write(fd,b'exit\r');until(fd,buf,b'BACK_LOCAL');until(fd,buf,b'fixture-local>')
                # Fish negotiates the terminal on every return to its prompt. Drain
                # those queries before/after the final user command as a real TTY would.
                os.write(fd,b'printf "%s%s\\\\n" FISH _DONE; exit\r')
                until(fd,buf,b'FISH_DONE')
                end=time.monotonic()+5
                while time.monotonic()<end:
                    got,status=os.waitpid(pid,os.WNOHANG)
                    if got:
                        pid=0; assert os.waitstatus_to_exitcode(status)==0; break
                    if select.select([fd],[],[],.08)[0]:
                        with contextlib.suppress(OSError): read_terminal(fd)
                assert pid==0, 'test fish failed to exit'
            finally:
                os.close(fd)
                if pid:
                    with contextlib.suppress(ChildProcessError,ProcessLookupError): os.kill(pid,signal.SIGKILL);os.waitpid(pid,0)
    finally: sp.run([tool,'stop'],env=env,capture_output=True,check=True,timeout=10)
    print('OK: stock Ghostty fish function (after first prompt) -> real +ssh -> clipboard-aware OpenSSH login; original shell restored, no clipboard read.')


if __name__=='__main__':
    with tempfile.TemporaryDirectory(dir='/tmp',prefix='ct-') as td: smoke(Path(td).resolve())
