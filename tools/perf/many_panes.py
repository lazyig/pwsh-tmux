#!/usr/bin/env python3
"""Many panes writing at once: elapsed time and server CPU, Linux and macOS.

usage: many_panes.py [TESTS] IMPL=BIN [IMPL=BIN ...]
  TESTS: comma list of seq,small,one,keys (default all)
  e.g.   many_panes.py old=/path/pwsh-tmux-0.5.11 new=target/release/pwsh-tmux tmux=$(which tmux)

seq    PANES windows each run `seq SEQ_N` at the same time (default 20 x 200000)
small  PANES windows each write SMALL_N chunks of 300 bytes, 0.2 ms apart (small reads,
       as macOS gives a pty's reader)
one    one window runs `seq 2000000`
keys   PANES windows run seq in a loop: the time of a `display-message -p` command
Each is run without a client and with one attached (a pty that is read and discarded).

Every server has a private -L socket in a temporary TMUX_TMPDIR and -f /dev/null, and is
ended with kill-server on that socket. Implementations take turns, the order reversed
every other repetition: only numbers of one run compare. Env: REPS (7), PANES, SEQ_N,
SMALL_N, JSON (a file for the raw samples). macOS also counts the server's system calls.
"""
import atexit, ctypes, fcntl, json, os, pty, shlex, shutil, signal, struct, subprocess, sys, tempfile, termios, threading, time

REPS = int(os.environ.get('REPS', '7'))
PANES = int(os.environ.get('PANES', '20'))
SEQ_N = int(os.environ.get('SEQ_N', '200000'))
SMALL_N = int(os.environ.get('SMALL_N', '2000'))
# (short: a socket path has about 100 bytes, which macOS's TMPDIR half takes)
WORK = tempfile.mkdtemp(prefix='mp-', dir='/tmp')
atexit.register(shutil.rmtree, WORK, ignore_errors=True)
ENV = dict(os.environ, TERM='xterm-256color', SHELL='/bin/sh', LANG='en_US.UTF-8', HOME=WORK, TMUX_TMPDIR=WORK)
for k in ('TMUX', 'TMUX_PANE', 'PWSH_TMUX', 'PWSH_TMUX_PANE'):
    ENV.pop(k, None)

SMALL = ('import os,sys,time\n'
         'for i in range(int(sys.argv[1])):\n'
         "    os.write(1, (b'%07d ' % i) + b'x' * 290 + b'\\r\\n')\n"
         '    time.sleep(0.0002)\n')


class TaskInfo(ctypes.Structure):  # macOS struct proc_taskinfo
    _fields_ = [(n, ctypes.c_uint64) for n in ('vsize', 'rss', 'user', 'system', 'tuser', 'tsystem')] + [
        (n, ctypes.c_int32) for n in ('policy', 'faults', 'pageins', 'cow', 'msent', 'mrecv', 'smach', 'sunix', 'csw',
                                      'threads', 'running', 'priority')]


def usage(pid):
    """user and system CPU seconds, context switches, RSS (MiB) and threads of a process."""
    if sys.platform == 'darwin':
        class Timebase(ctypes.Structure):
            _fields_ = [('numer', ctypes.c_uint32), ('denom', ctypes.c_uint32)]
        libc = ctypes.CDLL('/usr/lib/libSystem.dylib')
        tb = Timebase()
        libc.mach_timebase_info(ctypes.byref(tb))
        ti = TaskInfo()
        if libc.proc_pidinfo(pid, 4, ctypes.c_uint64(0), ctypes.byref(ti), ctypes.sizeof(ti)) != ctypes.sizeof(ti):
            raise OSError('proc_pidinfo')
        s = tb.numer / tb.denom / 1e9
        return {'user': ti.user * s, 'sys': ti.system * s, 'csw': ti.csw, 'syscalls': ti.smach + ti.sunix, 'rss': ti.rss / 2**20, 'threads': ti.threads}
    with open(f'/proc/{pid}/stat') as f:
        st = f.read()
    r = st[st.rfind(')') + 2:].split()
    clk = os.sysconf('SC_CLK_TCK')
    d = {'user': int(r[11]) / clk, 'sys': int(r[12]) / clk, 'threads': int(r[17]), 'csw': 0, 'rss': 0}
    for t in os.listdir(f'/proc/{pid}/task'):
        try:
            with open(f'/proc/{pid}/task/{t}/status') as f:
                for line in f:
                    if 'ctxt_switches' in line:
                        d['csw'] += int(line.split()[1])
        except OSError:
            pass
    with open(f'/proc/{pid}/status') as f:
        for line in f:
            if line.startswith('VmRSS:'):
                d['rss'] = int(line.split()[1]) / 1024
    return d


class Server:
    def __init__(self, binary, tag):
        self.bin, self.sock = binary, f'mp{os.getpid()}-{tag}'
        self.client = None

    def c(self, *args):
        return subprocess.run([self.bin, '-L', self.sock, '-f', '/dev/null', *args], env=ENV, check=True,
                              capture_output=True, text=True, timeout=300).stdout.strip()

    def start(self):
        self.c('new-session', '-d', '-s', 's', '-x', '120', '-y', '40', 'exec cat')
        self.pid = int(self.c('display-message', '-p', '#{pid}'))

    def attach(self):
        m, s = pty.openpty()
        fcntl.ioctl(s, termios.TIOCSWINSZ, struct.pack('HHHH', 40, 120, 0, 0))
        p = subprocess.Popen([self.bin, '-L', self.sock, 'attach', '-t', 's'], env=ENV, stdin=s, stdout=s,
                             stderr=s, start_new_session=True)
        os.close(s)

        def drain():
            try:
                while os.read(m, 1 << 20):
                    pass
            except OSError:
                pass
        threading.Thread(target=drain, daemon=True).start()
        self.client = (p, m)
        time.sleep(0.5)

    def stop(self):
        try:
            self.c('kill-server')
        except Exception:
            os.kill(self.pid, signal.SIGKILL)
        if self.client:
            p, m = self.client
            try:
                p.wait(5)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()
            os.close(m)


def run(binary, tag, test, attached):
    s = Server(binary, tag)
    s.start()
    try:
        if attached:
            s.attach()
        small = os.path.join(WORK, 'small.py')
        with open(small, 'w') as f:
            f.write(SMALL)
        panes = 1 if test == 'one' else PANES
        cmd = {'seq': f'seq {SEQ_N}', 'small': f'{shlex.quote(sys.executable)} {small} {SMALL_N}',
               'one': 'seq 2000000', 'keys': 'while :; do seq 100000; done'}[test]
        done = [os.path.join(WORK, f'done-{tag}-{i}') for i in range(panes)]
        go = os.path.join(WORK, f'go-{tag}')
        for p in done + [go]:
            if os.path.exists(p):
                os.unlink(p)
        for d in done:
            s.c('new-window', '-d', '-t', 's:', f'while [ ! -e {go} ]; do sleep 0.05; done; {cmd}; touch {d}; exec cat')
        time.sleep(0.5)
        u0 = usage(s.pid)
        t0 = time.monotonic()
        open(go, 'w').close()
        out = {}
        if test == 'keys':
            time.sleep(0.5)
            u0, t0 = usage(s.pid), time.monotonic()
            times = []
            while time.monotonic() - t0 < 3:
                a = time.monotonic()
                s.c('display-message', '-p', 'x')
                times.append((time.monotonic() - a) * 1000)
                time.sleep(0.02)
            times.sort()
            out = {'cmd_p50_ms': times[len(times) // 2], 'cmd_p90_ms': times[len(times) * 9 // 10]}
        else:
            while not all(os.path.exists(d) for d in done):
                if time.monotonic() - t0 > 300:
                    raise TimeoutError(test)
                time.sleep(0.01)
            out['elapsed_s'] = time.monotonic() - t0
        u1 = usage(s.pid)
        out.update({k: u1[k] - u0[k] for k in ('user', 'sys', 'csw', 'syscalls') if k in u1})
        out['cpu'] = out['user'] + out['sys']
        out['rss_mib'], out['threads'] = u1['rss'], u1['threads']
        return out
    finally:
        s.stop()


def med(v):
    v = sorted(v)
    return v[len(v) // 2] if len(v) % 2 else (v[len(v) // 2 - 1] + v[len(v) // 2]) / 2


def main():
    args = sys.argv[1:]
    tests = args.pop(0).split(',') if args and '=' not in args[0] else ['seq', 'small', 'one', 'keys']
    impls = [a.split('=', 1) for a in args]
    if not impls:
        sys.exit(__doc__)
    raw = {}
    for test in tests:
        for attached in (False, True):
            key = f'{test}{"+client" if attached else ""}'
            samples = {n: [] for n, _ in impls}
            for rep in range(REPS):
                for n, b in (impls if rep % 2 == 0 else impls[::-1]):
                    samples[n].append(run(os.path.abspath(b), f'{n}-{rep}', test, attached))
            raw[key] = samples
            print(f'## {key} (median [min-max], {REPS} runs)')
            for n, _ in impls:
                cols = []
                for k in samples[n][0]:
                    v = [x[k] for x in samples[n]]
                    cols.append(f'{k}={med(v):.2f} [{min(v):.2f}-{max(v):.2f}]')
                print(f'  {n:8} ' + '  '.join(cols), flush=True)
            if os.environ.get('JSON'):
                with open(os.environ['JSON'], 'w') as f:
                    json.dump(raw, f)


main()
