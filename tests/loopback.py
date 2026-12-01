"""macOS loopback tests: python3 -I tests/loopback.py [--wrapper].

With no flags, run the direct-host smoke test with a private pasteboard.
--wrapper runs interactive zsh logins with a fixture PNG, no GUI or personal config.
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
    return cargo_executable('CC_CLIP_TEST_RUNNER', ['test', '--bin', 'cc-remote-clip', '--no-run']), work, bins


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
def loopback(d, interactive_shell=False, jump=False):
    bins, home = d/'bin', d/'home'
    sshd = d/'sshd_config'
    sshd.write_text(f'HostKey {d}/host\nAuthorizedKeysFile {d}/client.pub\nUsePAM no\n'
        'PasswordAuthentication no\nKbdInteractiveAuthentication no\nStrictModes no\n'
        'PermitUserRC no\nDisableForwarding yes\nPrintMotd no\nPrintLastLog no\n'
        f'SetEnv HOME={home} ZDOTDIR={home} XDG_CONFIG_HOME={home}/.config PATH={bins}:/opt/homebrew/bin:/usr/bin:/bin\n')
    if interactive_shell:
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


def smoke(d):
    runner, work, bins = prepare(d)
    q = shlex.quote
    # Route the direct-host launcher to the fixture and record its upload paths.
    executable(bins / 'ssh', f'printf "%s\\n" "$@" >> {q(str(d / "ssh-args"))}\n'
               f'exec /usr/bin/ssh -F {q(str(d / "ssh_config"))} "$@"')
    with loopback(d) as accept:
        pid, fd = pty.fork()
        if not pid:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack('HHHH', 32, 110, 0, 0))
            os.execve(runner, [runner, '--ignored', '--exact', 'clipboard::mac::tests::loopback_session', '--nocapture'],
                      dict(os.environ, PATH=str(bins) + ':' + os.environ['PATH'], CLIP_TEST_CWD=str(work)))
        until = Terminal(fd).until
        try:
            server = accept()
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


def record_claude(d, work):
    # This audit starts only AFTER the user types 'claude' in the remote shell.
    # A record per SSH master distinguishes input from redisplayed output/history.
    bins = d/'bin'
    offline = bins/'offline-claude'
    (bins/'claude').rename(offline)
    guard = d/'fixture-input.py'  # sshd need not read the user's checkout (e.g. macOS Documents)
    shutil.copyfile(Path(__file__).with_name('fixture_input.py'), guard)
    command = shlex.join([sys.executable, '-I', str(guard), str(d), str(offline)])
    executable(bins/'claude', f'[ "$PWD" = {shlex.quote(str(work))} ] || exit 1\n'
        'set -- $SSH_CONNECTION\ncase "$2" in ""|*[!0-9]*) exit 1;; esac\n'
        f'exec {command}')


def fixture_env(d):
    home = d/'home'
    env = dict(HOME=str(home), CFFIXED_USER_HOME=str(home), ZDOTDIR=str(home), SHELL='/bin/zsh',
               PATH='/usr/bin:/bin:/usr/sbin:/sbin', LANG='en_US.UTF-8', TERM='xterm-256color',
               XDG_CONFIG_HOME=str(home/'.config'), TMPDIR=str(d/'tmp'),
               CLIP_TEST_IMAGE=str(d/'fixture.png'))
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
def pane(d, argv, env):
    pid, fd = pty.fork()
    if pid == 0:
        try:
            os.chdir(d/'home')
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack('HHHH', 32, 110, 0, 0))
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


def verify_cleanup(d, count):
    images = [path for _, path in uploads(d)]
    assert len(set(images)) == len(images) == count, 'expected a fresh upload per key'
    wait_for(lambda: all(not p.parent.exists() for p in images), 'remote grace-period cleanup', 10)
    for conn in {conn for conn, _ in uploads(d)}:
        port = conn.split()[1]
        log = d/('input-' + port)
        # The guard records every input byte, including rejected keys. Only the
        # expected bracketed pastes may have reached it; no Enter or raw Ctrl+V.
        sent = log.read_bytes()
        expected = [os.fsencode(path) for c, path in uploads(d) if c == conn]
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
    record_claude(d, work)
    env = fixture_env(d)
    runtime = d/'s'
    env.update(CLIP_TEST_RUNTIME=str(runtime), CLIP_TEST_ENABLED='1')
    assert not any(k.startswith(('GHOSTTY_', 'CC_REMOTE_CLIP_')) for k in env)
    with (d/'home'/'.zshrc').open('a') as rc:
        # A shell function for eligible interactive logins only. Rust libtest has no
        # argv passthrough: NUL is the only separator that cannot occur in an argv.
        rc.write('ssh() { printf "%s\\0" "$@" >| "$CLIP_TEST_ARGS" || return 1\n'
                 f'  command {shlex.join(argv)}\n}}\n')
    with loopback(d, interactive_shell=True, jump=True) as accept, contextlib.ExitStack() as shells:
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
        verify_cleanup(d, 3)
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


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument('--wrapper', action='store_true', help='two ordinary interactive ssh logins, one via -J; no GUI')
    opts = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='ct-', dir='/tmp') as directory:
        root = Path(directory).resolve()
        if opts.wrapper:
            wrapper(root)
        else:
            smoke(root)
