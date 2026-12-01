"""Exercise the actual terminal animation, without real accounts or model calls.
KILN_QA_PREVIEW_DIR exports the sampled ANSI frames for visual review.
"""
import os, shutil, shlex, subprocess as sp, tempfile, time
from pathlib import Path
root = Path(__file__).resolve().parents[1]
exe = os.environ.get('KILN_TEST_EXE', str(root / 'target/release/kiln'))
tmux = shutil.which('tmux')
if not tmux:
    raise SystemExit('Install tmux to run this terminal test.')
with tempfile.TemporaryDirectory() as tmp:
    d = Path(tmp)
    bins = d / 'bin'
    bins.mkdir()
    (bins / 'python3').symlink_to('/usr/bin/python3')
    import json
    (d / 'agents.json').write_text(json.dumps({'clay': ['/usr/bin/python3', str(root / 'bench/fakeagent.py')]}))
    dest = Path(os.environ.get('KILN_QA_PREVIEW_DIR', tmp))
    dest.mkdir(parents=True, exist_ok=True)
    server = 'kiln-firing-' + str(os.getpid())
    def tm(*args):
        return sp.check_output([tmux, '-L', server, *args], text=True)
    def capture():
        return tm('capture-pane', '-ept', 'k')
    def screen():
        return tm('capture-pane', '-pt', 'k')
    def click(label):
        for y, line in enumerate(screen().splitlines(), 1):
            if label in line:
                x = line.index(label) + 2
                tm('send-keys', '-t', 'k', '-l', f'\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m')
                return
        raise AssertionError((label, screen()))
    cmd = shlex.join(['env', 'PATH=' + str(bins), 'KILN_DATA=' + tmp,
        'KILN_COLOR=truecolor', 'NO_COLOR=', 'KILN_MOTION=off', exe, str(root)])
    tm('new-session', '-d', '-s', 'k', '-x', '150', '-y', '40', cmd)
    try:
        time.sleep(.6)
        still = capture()
        time.sleep(.25)
        assert still == capture(), 'Motion-off entrance was not stable'
        (dest / 'settled.ansi').write_text(still)
        click('Intro off')
        began = time.monotonic()
        frames = []
        for n in range(25):
            wait = began + n * .08 - time.monotonic()
            if wait > 0: time.sleep(wait)
            frame = capture()
            frames.append(frame)
            (dest / f'firing-{n:02}.ansi').write_text(frame)
        assert len(set(frames)) >= 10, 'Animation did not advance'
        time.sleep(.25)
        settled = capture()
        time.sleep(.25)
        assert settled == capture(), 'Entrance did not settle'
        click('Replay firing')
        time.sleep(.12)
        assert capture() != settled, 'Replay did not restart the brick'
        click('clay')
        began = time.monotonic()
        while time.monotonic()-began < 1.0 and 'Models' not in screen(): time.sleep(.02)
        assert 'Models' in screen(), 'The entrance delayed opening the conversation'
        tm('send-keys', '-t', 'k', '-l', 'type immediately')
        time.sleep(.1)
        assert 'type immediately' in screen(), 'Typing was lost during the transition'
        click('New conversation')
        time.sleep(.2)
        tm('resize-window', '-t', 'k', '-x', '80', '-y', '24')
        time.sleep(.2)
        (dest / 'compact.ansi').write_text(capture())
        assert 'Intro on' in screen(), screen()
        click('Intro on')
        time.sleep(.3)
        assert 'Intro off' in screen(), screen()
        tm('resize-window', '-t', 'k', '-x', '30', '-y', '16')
        time.sleep(.2)
        assert 'WHO\'S COMING' in screen(), screen()
        assert json.loads((d / 'intro-motion.json').read_text()) is False
        tm('resize-window', '-t', 'k', '-x', '150', '-y', '40')
        tm('respawn-pane', '-k', '-t', 'k', cmd.replace('KILN_MOTION=off ', ''))
        time.sleep(.5)
        if 'Models' in screen():
            click('New conversation')
            time.sleep(.2)
        assert 'Intro off' in screen(), ('Saved motion preference was not restored', screen())
        print('PASS persisted reduced motion, finite animation, replay, immediate launch and typing, compact layouts')
    finally:
        sp.run([tmux, '-L', server, 'kill-server'], capture_output=True)
