"""macOS loopback tests: python3 -I tests/loopback.py [--wrapper|--service|--relay|--relay-desktop].

--wrapper runs normal interactive zsh logins, with no GUI, clipboard or personal config.
Only --relay-desktop opens a GUI. It requires a person at the keyboard.
CC_CLIP_TEST_RUNNER may name an absolute, trusted prebuilt Cargo test executable.
CC_CLIP_TEST_BIN may likewise name the real cc-remote-clip binary for passthrough checks.
"""
import argparse
import base64
import contextlib
import fcntl
import json
import os
from pathlib import Path
import pty
import pwd
import re
import select
import shlex
import shutil
import signal
import socket
import struct
import subprocess as sp
import tempfile
import termios
import sys
import time


PNG = base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC')
FIXTURE = 'relay::tests::fixture_shell'
WRAPPER = 'wrapper::tests::fixture_connection'
ANSI = re.compile(rb'\x1b\[[0-?]*[ -/]*[@-~]')


def executable(path, body):
    path.write_text('#!/bin/sh\n' + body + '\n')
    path.chmod(0o700)


def cargo_executable(variable, args):
    path = os.environ.get(variable)
    if path:
        if not (Path(path).is_absolute() and Path(path).is_file() and os.access(path, os.X_OK)):
            raise ValueError(f'{variable} must name an absolute path to a trusted executable')
        return path
    built = sp.check_output(['cargo', *args, '--locked', '--offline', '--message-format=json'],
                            cwd=Path(__file__).resolve().parents[1], text=True, timeout=120)
    return next(obj['executable'] for obj in map(json.loads, built.splitlines()) if obj.get('executable'))


def prepare(d):
    cli = shutil.which('claude')
    assert cli, 'Claude Code must be installed locally to run the fixture'
    work = d / "project it's testing"
    config, home, bins = (d / name for name in ('config', 'home', 'bin'))
    for directory in (config, home, work, bins):
        directory.mkdir()
    (config / '.claude.json').write_text(json.dumps({'hasCompletedOnboarding': True, 'theme': 'dark',
        'projects': {str(work): {'hasTrustDialogAccepted': True}}}))
    # --bare skips keychain reads, plugins and hooks. Only loopback is used for
    # the provider and any HTTP(S) proxy; no recorded credential is present.
    q = shlex.quote
    executable(bins / 'claude', 'exec /usr/bin/env -i ' + ' '.join(q(s) for s in [
        'HOME=' + str(home), 'CLAUDE_CONFIG_DIR=' + str(config), 'PATH=/usr/bin:/bin',
        'TERM=xterm-256color', 'LANG=en_US.UTF-8', 'ANTHROPIC_BASE_URL=http://127.0.0.1:1',
        'ANTHROPIC_AUTH_TOKEN=local-fixture', 'CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1',
        'HTTP_PROXY=http://127.0.0.1:1', 'HTTPS_PROXY=http://127.0.0.1:1', 'NO_PROXY=127.0.0.1', cli,
        '--bare', '--strict-mcp-config']) + ';')
    for key in ('host', 'client'):
        sp.run(['/usr/bin/ssh-keygen', '-q', '-t', 'ed25519', '-C', 'fixture', '-N', '', '-f', d/key], check=True, timeout=10)
    return cargo_executable('CC_CLIP_TEST_RUNNER', ['test', '--no-run']), work, bins


def stop_child(child):
    if child.poll() is not None:
        return
    child.terminate()
    try:
        child.wait(timeout=3)
    except sp.TimeoutExpired:
        child.kill()
        child.wait(timeout=3)


@contextlib.contextmanager
def loopback(d, relay=False, jump=False):
    bins, home = d/'bin', d/'home'
    sshd = d/'sshd_config'
    sshd.write_text(f'HostKey {d}/host\nAuthorizedKeysFile {d}/client.pub\nUsePAM no\n'
        'PasswordAuthentication no\nKbdInteractiveAuthentication no\nStrictModes no\n'
        'PermitUserRC no\nDisableForwarding yes\nPrintMotd no\nPrintLastLog no\n'
        f'SetEnv HOME={home} ZDOTDIR={home} XDG_CONFIG_HOME={home}/.config PATH={bins}:/opt/homebrew/bin:/usr/bin:/bin\n')
    if relay:
        # sshd changes into the account's directory before handing off. Do not run its
        # interactive startup files there. A shell request still starts a real shell;
        # noninteractive mux commands (including the upload) retain the same semantics.
        gate = d/'session'
        executable(gate, f'export HOME={home} PATH={bins}:/usr/bin:/bin\n'
            f'cd {shlex.quote(str(home))} || exit 1\n'
            'if [ -n "${SSH_ORIGINAL_COMMAND:-}" ]; then\n'
            '  exec /bin/sh -c "$SSH_ORIGINAL_COMMAND"\nfi\n'
            f'printf "%s\\n" "$SSH_CONNECTION" >> {d}/masters\n'
            'unset SSH_AUTH_SOCK ENV\nexport PS1="remote-fixture> "\nexec /bin/sh -i')
        with sshd.open('a') as cfg:
            cfg.write(f'ForceCommand {gate}\n')
    with socket.socket() as listener, contextlib.ExitStack() as servers:
        listener.bind(('127.0.0.1', 0))
        listener.listen(2)
        port = listener.getsockname()[1]
        pub = (d/'host.pub').read_text().split()
        (d/'hosts').write_text(f'[127.0.0.1]:{port} {pub[0]} {pub[1]}\n')
        aliases = 'fixture jump' if jump else 'fixture'
        (d/'ssh_config').write_text(f'Host {aliases}\n HostName 127.0.0.1\n Port {port}\n'
            f' BatchMode yes\n IdentitiesOnly yes\n IdentityFile {d}/client\n IdentityAgent none\n'
            f' UserKnownHostsFile {d}/hosts\n GlobalKnownHostsFile /dev/null\n StrictHostKeyChecking yes\n'
            'Host *\n HostName 127.0.0.1\n Port 1\n BatchMode yes\n IdentityAgent none\n')
        if jump:
            # Only this hop can forward, and only to the ephemeral fixture endpoint.
            (d/'jump_config').write_text(sshd.read_text().replace('DisableForwarding yes',
                f'AllowTcpForwarding local\nPermitOpen 127.0.0.1:{port}\nAllowStreamLocalForwarding no\n'
                'AllowAgentForwarding no\nX11Forwarding no\nPermitTunnel no'))
        # Explicit accepts only. No system port or accept thread; an upload cannot
        # silently pass this test by creating a new TCP connection to the same host.
        def accept(timeout=12, via_jump=False):
            listener.settimeout(timeout)
            cfg = d/'jump_config' if via_jump else sshd
            with listener.accept()[0] as conn, (d/'server.log').open('ab') as log:
                proc = sp.Popen(['/usr/sbin/sshd', '-i', '-e', '-f', cfg], stdin=conn, stdout=conn, stderr=log)
            servers.callback(stop_child, proc)
            return proc
        yield accept


def text(data):
    return ANSI.sub(b'', data).decode('utf-8', 'replace')


class Terminal:
    def __init__(self, fd):
        self.fd = fd
        self.data = bytearray()

    def send(self, data):
        assert os.write(self.fd, data) == len(data)

    def until(self, pattern, timeout=18, start=None):
        if start is None:
            start = len(self.data)
        deadline = time.monotonic() + timeout
        while not re.search(pattern, text(self.data[start:])):
            left = deadline - time.monotonic()
            if left <= 0 or not select.select([self.fd], [], [], left)[0]:
                break
            data = os.read(self.fd, 65536)
            if not data:
                break
            self.data.extend(data)
        else:
            return
        raise AssertionError(f'did not see {pattern!r}; terminal tail: {self.data[-1200:]!r}')


def smoke(d, service):
    runner, work, bins = prepare(d)
    q = shlex.quote
    # Only the old launcher uses a PATH wrapper. The new pane cases run /usr/bin/ssh.
    executable(bins / 'ssh', f'printf "%s\\n" "$@" >> {q(str(d / "ssh-args"))}\n'
               f'exec /usr/bin/ssh -F {q(str(d / "ssh_config"))} "$@"')
    with loopback(d) as accept:
        if service:
            sockets = d / 's'; sockets.mkdir(mode=0o700)
            with (d / 'ssh_config').open('a') as cfg:
                cfg.write(f' ControlMaster auto\n ControlPersist no\n ControlPath {sockets}/fixturepane-%C\n')
        pid, fd = pty.fork()
        if not pid:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack('HHHH', 32, 110, 0, 0))
            if service:
                # A plain SSH login, no wrapper and no remote command.
                os.execv('/usr/bin/ssh', ['ssh', '-tt', '-F', str(d / 'ssh_config'), 'fixture'])
            os.execve(runner, [runner, '--ignored', '--exact', 'clipboard::mac::tests::loopback_session', '--nocapture'],
                      dict(os.environ, PATH=str(bins) + ':' + os.environ['PATH'], CLIP_TEST_CWD=str(work)))
        terminal = Terminal(fd)
        transcript, until = terminal.data, terminal.until
        try:
            server = accept()
            if service:
                until(r'(?m)[❯>$#]\s*')
                # As the user would, enter a directory and launch Claude after login.
                os.write(fd, ('cd ' + q(str(work)) + '; ' + q(str(bins / 'claude')) + '\r').encode())
                until('Claude Code')
                until_prompt = bytes(transcript)
                if '❯'.encode() not in until_prompt[until_prompt.rfind(b'Claude Code'):]: until('❯')
                data = PNG
                fixture = d / 'fixture.png'; fixture.write_bytes(data)
                probe = sp.run([runner, '--ignored', '--exact', 'service::tests::existing_master', '--nocapture'], capture_output=True, text=True,
                    timeout=15, env=dict(os.environ, CLIP_TEST_PID=str(pid), CLIP_TEST_SOCKETS=str(sockets), CLIP_TEST_IMAGE=str(fixture)))
                assert not probe.returncode, probe.stdout + probe.stderr + repr(sp.check_output(['/bin/ps','-p',str(pid),'-o','tty=,comm=']))
                image = Path(re.search(r'PASTE_PATH=(/tmp/cc-clip\.\w+/image.png)',probe.stdout)[1]); assert image.read_bytes() == data
                os.write(fd, b'\x1b[200~' + str(image).encode() + b'\x1b[201~')  # Ghostty's input text, without controlling the real GUI
                until(r'\[Image\s*#1\]')
                for _ in range(3): os.write(fd, b'\x03'); time.sleep(0.15)
                print('OK: ordinary ssh shell -> manual claude; master PID/TTY lookup, channel upload, real image chip (GUI shortcut simulated)')
                return
            until('❯')
            os.write(fd, b'\x16')
            until(r'\[Image\s*#1\]')
            os.write(fd, b'\x1b[118;5u')
            until(r'\[Image\s*#2\]')
            path = re.search(r'/tmp/cc-clip-[A-Za-z0-9]+/1\.png', (d / 'ssh-args').read_text())
            assert path, 'first upload command missing'
            remote = Path(path.group()).parent  # The fixture server shares this filesystem.
            first, second = remote / '1.png', remote / '2.png'
            assert first.read_bytes() == second.read_bytes() and first.read_bytes().startswith(b'\x89PNG')
            assert first.stat().st_mode & 0o777 == 0o600 and remote.stat().st_mode & 0o777 == 0o700
            # A first interrupt may just clear the draft. Double Ctrl+C exits.
            for _ in range(3):
                os.write(fd, b'\x03')
                time.sleep(0.15)
            until('test result: ok')
            assert os.waitpid(pid, 0)[1] == 0
            assert not remote.exists(), 'remote session left its image directory behind'
        finally:
            with contextlib.suppress(ChildProcessError, ProcessLookupError):
                if not os.waitpid(pid, os.WNOHANG)[0]:
                    os.kill(pid, signal.SIGKILL)
                    os.waitpid(pid, 0)
            os.close(fd)
        server.wait(timeout=5)
    print('OK: private pasteboard → Ctrl+V → OpenSSH → two actual Claude Code image chips (not submitted)')


def wait_for(test, description, timeout=10):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = test()
        if value:
            return value
        time.sleep(.08)
    raise AssertionError(f'timed out waiting for {description}')


def uploads(d):
    log = d/'uploads'
    rows = log.read_text().splitlines() if log.exists() else []
    result = []
    for row in rows:
        conn, path = row.split('\t')
        assert re.fullmatch(rb'/tmp/cc-clip\.[A-Za-z0-9]{10}', path.encode()), row
        result.append((conn, Path(path)/'image.png'))
    return result


def check_image(image):
    wait_for(lambda: image.is_file() and image.read_bytes() == PNG, 'exact fixture PNG')
    assert image.stat().st_mode & 0o777 == 0o600
    assert image.parent.stat().st_mode & 0o777 == 0o700


# Darwin's BSD 'script -r' records the bytes delivered to and printed by the real app.
# stamprec: uint64 len, uint64 sec, uint32 usec, uint32 direction (native endian).
STAMP = struct.Struct('=QQII')


def recorded_input(path):
    data, result, pos = path.read_bytes(), bytearray(), 0
    while pos + STAMP.size <= len(data):
        length, _, _, kind = STAMP.unpack_from(data, pos)
        assert kind in b'seio', f'unrecognized macOS script -r record {kind}'
        pos += STAMP.size
        if pos + length > len(data):
            break  # output can be growing, but the observed input must be complete
        if kind == ord('i'):
            result.extend(data[pos:pos+length])
        pos += length
    return bytes(result)


def record_claude(d, work, guarded=False):
    # This audit starts only AFTER the user types 'claude' in the remote shell.
    # A record per SSH master distinguishes input from redisplayed output/history.
    bins = d/'bin'
    offline = bins/'offline-claude'
    (bins/'claude').rename(offline)
    if guarded:
        guard = d/'fixture-input.py'  # sshd need not read the user's checkout (e.g. macOS Documents)
        shutil.copyfile(Path(__file__).with_name('fixture_input.py'), guard)
        command = shlex.join([sys.executable, '-I', str(guard), str(d), str(offline)])
    else:
        command = f'/usr/bin/script -Frq "{d}/input-$2" {shlex.quote(str(offline))}'
    executable(bins/'claude', f'[ "$PWD" = {shlex.quote(str(work))} ] || exit 1\n'
        'set -- $SSH_CONNECTION\ncase "$2" in ""|*[!0-9]*) exit 1;; esac\n'
        f'exec {command}')


def fixture_env(d):
    home = d/'home'
    env = dict(HOME=str(home), CFFIXED_USER_HOME=str(home), ZDOTDIR=str(home), SHELL='/bin/zsh',
               PATH='/usr/bin:/bin:/usr/sbin:/sbin', LANG='en_US.UTF-8', TERM='xterm-256color',
               XDG_CONFIG_HOME=str(home/'.config'), TMPDIR=str(d/'tmp'),
               CLIP_TEST_IMAGE=str(d/'fixture.png'), CLIP_TEST_SOCKETS=str(d/'s'))
    for name in ('s', 'tmp'):
        (d/name).mkdir(mode=0o700)
    (d/'fixture.png').write_bytes(PNG)
    (home/'.zshrc').write_text('PS1="local-fixture> "\nRPS1=\nunset HISTFILE\nbindkey -e\n'
        r'''_fixture_v() { LBUFFER+="'passed Ctrl+V'"; }''' + '\nzle -N _fixture_v\nbindkey "^V" _fixture_v\n')
    # Observe only directories allocated by *this* fixture server, not other /tmp/cc-clip.*.
    executable(d/'bin'/'mktemp', 'p=$(/usr/bin/mktemp "$@") || exit 1\n'
        f'printf "%s\\t%s\\n" "$SSH_CONNECTION" "$p" >> {d}/uploads\nprintf "%s\\n" "$p"')
    return env


@contextlib.contextmanager
def pane(d, argv, env, name=None):
    pid, fd = pty.fork()
    if pid == 0:
        try:
            os.chdir(d/'home')
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack('HHHH', 32, 110, 0, 0))
            if name is not None:  # legacy relay only; a plain wrapper test adds NO terminal identity
                env = dict(env, GHOSTTY_SURFACE_ID=name, CLIP_TEST_READ_LOG=str(d/name))
            os.execve(argv[0], argv, env)
        finally:
            os._exit(127)
    try:
        yield Terminal(fd)
    finally:
        # Closing the outer PTY sends a hangup. Only reap/signal our own child.
        os.close(fd)
        if not os.waitpid(pid, os.WNOHANG)[0]:
            with contextlib.suppress(ProcessLookupError):
                os.kill(pid, signal.SIGHUP)
            try:
                wait_for(lambda: os.waitpid(pid, os.WNOHANG)[0], 'PTY child exit', 3)
            except AssertionError:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)


def verified_mux(d, surface):
    if not re.fullmatch(r'[A-Za-z0-9]{1,24}', surface):
        raise RuntimeError('no valid pane ID; do not press Control+V')
    sockets = [p for p in (d/'s').glob(surface+'-*') if p.is_socket()
               and re.fullmatch('[0-9a-fA-F]{40}', p.name[len(surface)+1:])]
    if len(sockets) != 1:
        raise RuntimeError('missing or ambiguous fixture mux; do not press Control+V')
    check = sp.run(['/usr/bin/ssh', '-F', '/dev/null', '-S', str(sockets[0]), '-o', 'ProxyCommand=false',
                    '-o', 'BatchMode=yes', '-O', 'check', 'fixture.invalid'], capture_output=True, timeout=4)
    master = re.search(rb'\(pid=(\d+)\)', check.stderr)
    if check.returncode or not master:
        raise RuntimeError('fixture mux is not live; do not press Control+V')
    return int(master[1])


def synthetic(d, work, argv, env, accept):
    with contextlib.ExitStack() as panes:
        sessions = []
        for name in ('fixtureA', 'fixtureB'):
            term = panes.enter_context(pane(d, argv, env, name))
            term.until('local-fixture>')
            # The local zsh widget inserts an argument; executing echo demonstrates
            # that the original ^V reached the shell with no fixture clipboard read.
            term.send(b'echo \x16\r')
            term.until(r'(?m)^passed Ctrl\+V\r?$')
            assert not (d/name).exists() or not (d/name).stat().st_size
            term.send(f'ssh -F {d}/ssh_config fixture\r'.encode())
            accept()
            term.until('remote-fixture>')
            connection = (d/'masters').read_text().splitlines()[-1]
            master = verified_mux(d, name)  # Fail before launching a loopback Claude without a mux.
            term.send(('cd ' + shlex.quote(str(work)) + ' && claude\r').encode())
            term.until(r'Claude Code[\s\S]*❯')
            sessions.append((term, connection, name, master))
        assert sessions[0][1] != sessions[1][1] and sessions[0][3] != sessions[1][3], 'reused master'
        for n, (i, chip) in enumerate(((0, 1), (1, 1), (0, 2)), 1):
            term, expected, name, master = sessions[i]
            if verified_mux(d, name) != master:
                raise RuntimeError('SSH master changed; Control+V not sent')
            term.send(b'\x16')  # Only a key. Never write a path or bracketed paste to the PTY.
            term.until(r'\[Image\s*#' + str(chip) + r'\]')
            rows = uploads(d)
            assert len(rows) == n and rows[-1][0] == expected, 'uploaded on the wrong SSH master'
            check_image(rows[-1][1])
        assert (d/'fixtureA').read_bytes() == b'RR' and (d/'fixtureB').read_bytes() == b'R'
        verify_cleanup(d, 3)
        for term, *_ in sessions:
            for _ in range(3):
                term.send(b'\x03')  # clear an unsent draft and exit Claude
                time.sleep(.15)
            term.until('remote-fixture>')
            term.send(b'exit\r')
            term.until('local-fixture>')
            term.send(b'exit\r')
            term.until('test result: ok')
    print('OK (synthetic PTY keys, not desktop): local zsh passed ^V; two real SSH masters to one peer; '
          'drafts A=[Image #1], [Image #2] and B=[Image #1]; private PNGs expired; no prompt submitted.')


def verify_cleanup(d, count, raw=False):
    images = [path for _, path in uploads(d)]
    assert len(set(images)) == len(images) == count, 'expected a fresh upload per key'
    wait_for(lambda: all(not p.parent.exists() for p in images), 'remote grace-period cleanup', 10)
    for conn in {conn for conn, _ in uploads(d)}:
        port = conn.split()[1]
        log = d/('input-' + port)
        sent = log.read_bytes() if raw else recorded_input(log)
        # The desktop may also send terminal-query replies. Check input, not echo, for
        # Enter (including CSI-u) and compare every bracketed frame exactly.
        assert not re.search(rb'[\r\n]|\x1b\[(?:13u|13;[0-9:]+u|27;[0-9]+;13~)', sent), (
            f'unexpected Enter delivered to Claude: {sent!r}')
        frames = re.findall(rb'\x1b\[200~([^\x1b]*)\x1b\[201~', sent)
        expected = [os.fsencode(path) for c, path in uploads(d) if c == conn]
        assert frames == expected, 'wrong framed paste to Claude'
        if raw:  # synthetic PTYs produce no terminal-query replies
            assert sent == b''.join(b'\x1b[200~' + path + b'\x1b[201~' for path in expected), sent


def passthrough(d, env, program, accept):
    # Real CLI for restricted cases; NEVER send paste keys or launch Claude here.
    # Compare bytes/exit codes with stock ssh without invoking personal config.
    original, wrapped = ['/usr/bin/ssh'], [program, 'ssh-wrapper']
    cfg = ['-F', str(d/'ssh_config')]
    for flags in (['-V'], ['-G', *cfg, 'fixture'], ['-Q', 'cipher']):
        native, actual = [sp.run(cmd + flags, stdin=sp.DEVNULL, capture_output=True, env=env, timeout=8)
                          for cmd in (original, wrapped)]
        assert (actual.returncode, actual.stdout, actual.stderr) == (0, native.stdout, native.stderr), (
            f'changed ssh {flags} response', actual.stdout, actual.stderr)
        assert native.returncode == 0
    # A piped, non-PTY remote command uses its real stdout, stderr and exit code.
    cmd = ['-T', *cfg, 'fixture', 'IFS= read -r x; printf "<%s>" "$x"; printf err >&2; exit 23']
    with sp.Popen(wrapped + cmd, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, env=env) as p:
        try:
            accept()
            out, err = p.communicate(b'fixture space and "quotes"\n', timeout=10)
            assert (p.returncode, out, err) == (23, b'<fixture space and "quotes">', b'err'), (out, err)
        finally:
            stop_child(p)
    # Even with local stdin/stdout attached to a terminal, a host + remote command
    # must keep native behavior/exit status and must not force a remote shell login.
    call = shlex.join(wrapped + cfg + ['fixture', 'printf restricted-command; exit 47'])
    executable(d/'home/run-tty-check', 'printf "TTY check ready\\n"\n' + call + '; printf " status=%s\\n" "$?"')
    with pane(d, ['/bin/zsh', '-i'], env) as terminal:
        terminal.until('local-fixture>')
        terminal.send(b'./run-tty-check\r')
        terminal.until(r'(?m)^TTY check ready\r?$')
        accept()
        terminal.until(r'(?m)^restricted-command status=47\r?$')
    assert not (d/'masters').exists() and not uploads(d), 'restricted call opened an interactive shell or uploaded'


def wrapper_reads(d, i):
    path = d/f'reads-{i}'
    return path.read_bytes() if path.exists() else b''


def wrapper(d):
    if not __debug__:
        raise RuntimeError('do not disable fixture assertions with Python -O')
    runner, work, _ = prepare(d)
    program = cargo_executable('CC_CLIP_TEST_BIN', ['build', '--bin', 'cc-remote-clip'])
    assert (WRAPPER + ': test') in sp.check_output([runner, '--list'], text=True, timeout=8), 'missing wrapper fixture'
    argv = [runner, '--ignored', '--exact', WRAPPER, '--nocapture', '--test-threads=1']
    record_claude(d, work, guarded=True)
    env = fixture_env(d)
    runtime = d/'s'
    del env['CLIP_TEST_SOCKETS']  # no legacy per-terminal config, service, or surface ID
    env.update(CLIP_TEST_RUNTIME=str(runtime), CLIP_TEST_ENABLED='1')
    assert not any(k.startswith(('GHOSTTY_', 'CC_REMOTE_CLIP_')) for k in env)
    with (d/'home'/'.zshrc').open('a') as rc:
        # A shell function for eligible interactive logins only. Rust libtest has no
        # argv passthrough: NUL is the only separator that cannot occur in an argv.
        rc.write('ssh() { printf "%s\\0" "$@" >| "$CLIP_TEST_ARGS" || return 1\n'
                 f'  command {shlex.join(argv)}\n}}\n')
    with loopback(d, relay=True, jump=True) as accept, contextlib.ExitStack() as shells:
        passthrough(d, env, program, accept)
        config = d/'ssh_config'
        port = re.search(r'(?m)^ Port (\d+)$', config.read_text())[1]
        assert 'Control' not in config.read_text(), 'fixture must not supply SSH multiplexing'
        sessions = []
        flags = [['-F', str(config), '-p', port, 'fixture'], ['-F', str(config), '-J', 'jump', 'fixture']]
        for i, args in enumerate(flags):
            local = dict(env, CLIP_TEST_ARGS=str(d/f'args-{i}'), CLIP_TEST_READ_LOG=str(d/f'reads-{i}'))
            term = shells.enter_context(pane(d, ['/bin/zsh', '-i'], local))
            term.until('local-fixture>')
            mark_at = len(term.data)
            term.send(b'echo \x16\r')  # fixture zle widget, no wrapper or real clipboard
            term.until(r'(?m)^passed Ctrl\+V\r?$', start=mark_at)
            term.until(r'passed Ctrl\+V[\s\S]*?local-fixture>', start=mark_at)
            assert not wrapper_reads(d, i)
            term.send((shlex.join(['ssh', *args]) + '\r').encode())
            term.until(r'wrapper::tests::fixture_connection \.\.\.')  # drain the shell and libtest startup output before accept
            try:
                if '-J' in args:
                    accept(via_jump=True)
                accept()
            except socket.timeout:
                term.until('remote-fixture>', timeout=1)
                raise
            term.until('remote-fixture>')
            assert (d/f'args-{i}').read_bytes() == b''.join(os.fsencode(arg) + b'\0' for arg in args)
            masters = (d/'masters').read_text().splitlines()
            assert len(set(masters)) == len(masters) == i + 1, 'expected a distinct interactive connection'
            conn = masters[-1]
            mark = d/('input-' + conn.split()[1])
            assert not mark.exists() and b'Claude Code' not in term.data, 'Claude started before the user asked'
            assert not wrapper_reads(d, i), 'read clipboard eagerly during login'
            sockets = [p for p in runtime.rglob('*') if p.is_socket()]
            assert len(sockets) == i + 1 and len({p.parent for p in sockets}) == len(sockets)
            assert all(p.parent.parent == runtime and p.parent.stat().st_mode & 0o777 == 0o700 for p in sockets)
            term.send(('cd ' + shlex.quote(str(work)) + ' && claude\r').encode())
            term.until(r'Claude Code[\s\S]*❯')
            if not mark.is_file():
                raise RuntimeError('no input fuse; Control+V not sent')
            sessions.append((term, conn))
        for n, (i, chip) in enumerate(((0, 1), (1, 1), (0, 2)), 1):
            term, expected = sessions[i]
            term.send(b'\x16')  # only the actual key; never inject a remote path from this side
            term.until(r'\[Image\s*#' + str(chip) + r'\]')
            rows = uploads(d)
            assert len(rows) == n and rows[-1][0] == expected, f'wrong SSH connection for key #{n}'
            check_image(rows[-1][1])
        assert [wrapper_reads(d, i) for i in range(2)] == [b'RR', b'R']
        verify_cleanup(d, 3, raw=True)  # raw server input, including any rejected keys
        for i, (term, _) in enumerate(sessions):
            for _ in range(3):
                term.send(b'\x03')
                time.sleep(.15)
            term.until('remote-fixture>')
            term.send(b'exit\r')
            term.until('local-fixture>')
            assert b'test result: ok' in term.data, 'ssh wrapper failed on exit'
            assert len(list(runtime.iterdir())) == 1 - i, 'per-login control directory not removed'
    print('OK (ordinary zsh PTYs, no Ghostty or desktop): native SSH query/command passthrough; '
          'direct -p and -J loopback logins; manual offline Claude; A got two chips, B one, '
          'on their own SSH connections; no Enter, no general clipboard; images and muxes removed.')


def require_no_legacy_service():
    # Do not probe the daemon via the paste protocol or try to stop it. Refuse
    # even a stale socket/lock, using the real uid rather than the fixture HOME.
    # These artifacts normally persist after shutdown, so a second accidental
    # handler appearing during a run prevents the final success check as well.
    root = Path('/tmp') / f'cc-clip-{os.getuid()}'
    home = Path(pwd.getpwuid(os.getuid()).pw_dir)
    paths = [root/'service.sock', root/'service.lock',
             home/'Library/Services/CC Remote Image.workflow',
             Path('/Library/Services/CC Remote Image.workflow')]
    for path in paths:
        try:
            path.lstat()
        except FileNotFoundError:
            continue
        raise RuntimeError(f'legacy service/workflow artifact {path.name!r} exists; '
                           'use a clean macOS test account (do not delete anything)')


def physical(d, work, argv, env, accept):
    if not __debug__:
        raise RuntimeError('do not run acceptance checks with Python -O')
    if not sys.stdin.isatty():
        raise RuntimeError('physical test requires a person at a macOS terminal')
    bundle = Path('/Applications/Ghostty.app')
    if not os.access(bundle/'Contents/MacOS/ghostty', os.X_OK):
        raise RuntimeError('install Ghostty in /Applications to use --relay-desktop')
    require_no_legacy_service()
    for domain in ('com.mitchellh.ghostty', '-g'):
        prefs = sp.run(['/usr/bin/defaults', 'read', domain, 'NSUserKeyEquivalents'],
                       capture_output=True, text=True, timeout=4)
        if prefs.returncode == 0:
            if '^v' in prefs.stdout.lower():
                raise RuntimeError('Control+V has a menu binding; use a clean macOS test account')
        elif 'does not exist' not in (prefs.stderr + prefs.stdout).lower():
            raise RuntimeError('could not check for conflicting menu shortcuts; no window opened')
    title = 'LOCAL RELAY TEST ' + d.name
    transcript = d/'desktop-output'
    start = d/'start-pane'
    # Strip also anything Ghostty picks up from the desktop's login environment,
    # retaining its *actual* per-window ID, not a synthetic surface identifier.
    executable(start, 'set -eu\n: "${GHOSTTY_SURFACE_ID:?not a Ghostty surface}"\n'
        f'printf "%s\\n" "$GHOSTTY_SURFACE_ID" > {d}/surface\n'
        'exec /usr/bin/env -i "GHOSTTY_SURFACE_ID=$GHOSTTY_SURFACE_ID" ' + shlex.join([
            *(k+'='+v for k, v in dict(env, CLIP_TEST_READ_LOG=str(d/'desktop-reads')).items()),
            '/usr/bin/script', '-Fq', str(transcript), *argv]))
    # -n explicitly starts another app instance, -g does not steal focus, -W waits
    # for that instance. 'open' is ONLY a waiter; never signal a Ghostty process.
    args = ['/usr/bin/open', '-n', '-g', '-W', '-a', str(bundle)]
    for k, v in env.items():
        args += ['--env', k + '=' + v]
    args += ['--args', '--config-default-files=false', '--window-save-state=never', '--shell-integration=none',
            r'--keybind=ctrl+v=text:\x16', '--macos-applescript=false', '--clipboard-read=deny', '--clipboard-write=deny', '--auto-update=off',
            '--confirm-close-surface=false', '--quit-after-last-window-closed=true', '--title='+title,
            '--working-directory='+str(d/'home'), '--command=direct:'+str(start)]
    print(f'Click only the NEW background window titled "{title}". Type manually (do not paste):\n'
          f'  1. At local-fixture>:  ssh -F {d}/ssh_config fixture\n'
          f'  2. At remote-fixture>:  cd {shlex.quote(str(work))} && claude\n'
          '  3. STOP at the empty Claude prompt. Do not press Control+V until this terminal says\n'
          '     READY for each key. Do not press Return in Claude.\n'
          'Do not start a CC Remote Clip service during this test. A test PNG is already staged;\n'
          'do NOT copy anything. No key is sent by the harness. Check this terminal for the\n'
          'verification result and the instruction to close the labeled test window.', flush=True)
    with (d/'launch.log').open('wb') as log:
        waiter = sp.Popen(args, cwd=d/'home', env=env, stdin=sp.DEVNULL, stdout=log, stderr=log)
        try:
            def running():
                require_no_legacy_service()
                if waiter.poll() is not None:
                    raise AssertionError(f'open -W returned before verification ({waiter.returncode})')
                return True
            wait_for(lambda: running() and (d/'surface').exists(), 'dedicated Ghostty window', 15)
            accept(timeout=90)
            wait_for(lambda: running() and transcript.exists() and re.search(r'Claude Code[\s\S]*❯',
                     text(transcript.read_bytes())), 'manual Claude launch', 90)
            surface = (d/'surface').read_text().strip()
            master = verified_mux(d, surface)
            for n in (1, 2):
                if verified_mux(d, surface) != master:
                    raise RuntimeError('fixture master changed; do not press Control+V')
                print(f'READY for key #{n}. In "{title}" press physical Control+V once now.', flush=True)
                wait_for(lambda: running() and len(uploads(d)) >= n, f'physical Control+V #{n} upload', 75)
                check_image(uploads(d)[n-1][1])
                wait_for(lambda: running() and re.search(r'\[Image\s*#' + str(n) + r'\]',
                         text(transcript.read_bytes())), f'displayed image chip #{n}', 10)
            assert (d/'desktop-reads').read_bytes() == b'RR', 'expected exactly two fixture clipboard reads'
            assert all(conn == (d/'masters').read_text().strip() for conn, _ in uploads(d))
            verify_cleanup(d, 2)
            assert running()
            print(f'Attachments verified. Close only the test window titled "{title}" now.', flush=True)
            assert waiter.wait(timeout=90) == 0, 'open -W did not confirm the test app exited'
        finally:
            if waiter.poll() is None:
                stop_child(waiter)  # Only our /usr/bin/open process, not a GUI PID.
                print(f'If still open, close only the window titled "{title}" manually.', file=sys.stderr)
    print('OK (operator-driven Ghostty): two fixture PNGs shown as real Claude image chips; '
          'remote files expired and no prompt was submitted. No general clipboard was used by the fixture.')


def relay(d, desktop):
    runner, work, _ = prepare(d)
    record_claude(d, work)
    argv = [runner, '--ignored', '--exact', FIXTURE, '--nocapture', '--test-threads=1']
    assert (FIXTURE + ': test') in sp.check_output([runner, '--list'], text=True, timeout=10), 'missing Rust fixture'
    env = fixture_env(d)
    with loopback(d, relay=True) as accept:
        with (d/'ssh_config').open('a') as cfg:
            # HostName above is 127.0.0.1; match the *typed alias*, not its resolved name.
            cfg.write('Match originalhost fixture sessiontype shell\n ControlMaster auto\n ControlPersist no\n'
                      f' ControlPath {d}/s/${{GHOSTTY_SURFACE_ID}}-%C\n')
        (physical if desktop else synthetic)(d, work, argv, env, accept)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--wrapper', action='store_true', help='two ordinary interactive ssh logins, one via -J; no GUI')
    mode.add_argument('--service', action='store_true', help='legacy GUI-service transfer (paste simulated)')
    mode.add_argument('--relay', action='store_true', help='synthetic Ctrl+V in two independent PTYs')
    mode.add_argument('--relay-desktop', action='store_true', help='open a fresh Ghostty for physical keyboard input')
    opts = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='ct-', dir='/tmp') as directory:
        root = Path(directory).resolve()
        if opts.wrapper:
            wrapper(root)
        elif opts.relay or opts.relay_desktop:
            relay(root, opts.relay_desktop)
        else:
            smoke(root, opts.service)
