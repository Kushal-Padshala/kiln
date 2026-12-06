# Isolated terminal regression for provider setup. Uses stub CLIs, never real credentials.
import os,shlex,shutil,subprocess as sp,tempfile,time
from pathlib import Path
root=Path(__file__).resolve().parents[1]
tmux=shutil.which('tmux')
if not tmux: raise SystemExit('Install tmux to run this terminal test.')
exe=os.environ.get('KILN_TEST_EXE',str(root/'target/release/kiln'))
with tempfile.TemporaryDirectory() as tmp:
 d=Path(tmp);bin=d/'bin';bin.mkdir();(bin/'python3').symlink_to('/usr/bin/python3')
 (bin/'claude').write_text('''#!/usr/bin/python3
import sys,json,pathlib,time
with open(pathlib.Path(__file__).parent/'calls','a') as log: log.write(' '.join(sys.argv[1:])+'\\n')
p=pathlib.Path(__file__).parent/'logged'
if sys.argv[1:3]==['auth','status']:
 if (p.parent/'delay').exists(): time.sleep(2)
 print(json.dumps({'loggedIn':p.exists(),'authMethod':'claude.ai'}));sys.exit(0)
if sys.argv[1:3]==['auth','login']:
 input('TEST LOGIN - press enter to finish: ')
 if (p.parent/'fail').exists(): sys.exit(1)
 p.touch();sys.exit(0)
sys.exit(1)
''');(bin/'claude').chmod(0o755)
 server='onboard-'+str(os.getpid())
 def tm(*a):return sp.check_output([tmux,'-L',server,*a],text=True)
 def screen():time.sleep(.2);return tm('capture-pane','-pt','k')
 def keys(s):tm('send-keys','-t','k','-l',s)
 def click(s):
  for y,l in enumerate(screen().splitlines(),1):
   if s in l:
    x=l.index(s)+2;keys(f'\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m');time.sleep(.2);return
  raise AssertionError((s,screen()))
 def press(s):
  for y,l in enumerate(screen().splitlines(),1):
   if l.strip()==s:
    x=l.index(s)+2;keys(f'\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m');time.sleep(.2);return
  raise AssertionError((s,screen()))
 def capture(name):
  preview=Path(os.environ.get('KILN_QA_PREVIEW_DIR',tmp));preview.mkdir(parents=True,exist_ok=True)
  (preview/(name+'.ansi')).write_text(tm('capture-pane','-ept','k'))
 # Stub gh: signed out until its browser login "finishes"; never touches real GitHub.
 (bin/'gh').write_text('''#!/usr/bin/python3
import sys,pathlib
p=pathlib.Path(__file__).parent/'gh_logged'
with open(pathlib.Path(__file__).parent/'calls','a') as log: log.write('gh '+' '.join(sys.argv[1:])+'\\n')
if sys.argv[1:3]==['auth','status']:
 if p.exists(): print('  ✓ Logged in to github.com account octo (keyring)')
 else: print('You are not logged into any GitHub hosts.');sys.exit(1)
 sys.exit(0)
if sys.argv[1:3]==['auth','login']:
 input('TEST GH LOGIN - press enter to finish: ');p.touch();sys.exit(0)
sys.exit(1)
''');(bin/'gh').chmod(0o755)
 # The scenery shares rows with the buttons; press() matches whole lines, so keep it off here.
 cmd=shlex.join(['env','PATH='+str(bin),'KILN_DATA='+tmp,'KILN_COLOR=truecolor','NO_COLOR=','KILN_SCENE=off','KILN_MOTION=off',exe,tmp])
 tm('new-session','-d','-s','k','-x','150','-y','40',cmd)
 tm('set-window-option','-t','k','remain-on-exit','on')
 try:
  time.sleep(1.1);assert 'Who works with you?' in screen() and 'Sign in to connect' in screen(),screen();capture('welcome')
  # Outside tools during onboarding: a strip of chips, keys go in a hidden field.
  assert 'tools' in screen() and '○ Linear' in screen() and 'or ask any agent' in screen(),screen()
  click('Linear');assert 'Connect Linear' in screen() and 'Agents never see it' in screen(),screen();capture('linear-key')
  keys('lin_api_SECRETVALUE');s=screen();assert 'SECRETVALUE' not in s and '•••' in s,s
  tm('send-keys','-t','k','Escape');assert 'nothing was saved' in screen() and 'Connect Linear' not in screen(),screen()
  click('Linear');keys('lin_api_SECRETVALUE');tm('send-keys','-t','k','Enter');time.sleep(1)
  s=screen();assert 'SECRETVALUE' not in s and 'Connect Linear' not in s,s
  assert 'SECRETVALUE' not in ''.join(p.read_text(errors='ignore') for p in Path(tmp).rglob('*') if p.is_file() and p.stat().st_size<5_000_000),'key written to kiln data'
  click('GitHub');assert 'TEST GH LOGIN' in screen(),screen()
  tm('send-keys','-t','k','Enter');time.sleep(1.2)
  assert '● GitHub octo' in screen() and 'GitHub connected' in screen(),screen();capture('github-linked')
  click('claude');assert 'Sign in with your Claude account.' in screen(),screen();capture('connect')
  (bin/'fail').touch()
  press('Sign in');assert 'TEST LOGIN' in screen(),screen()
  tm('send-keys','-t','k','Enter');time.sleep(.7)
  assert 'Sign-in did not complete' in screen(),screen()
  (bin/'fail').unlink()
  press('Sign in');assert 'TEST LOGIN' in screen(),screen()
  tm('send-keys','-t','k','Enter');time.sleep(.7)
  assert 'Subscription connected' in screen(),screen();capture('connected')
  tm('send-keys','-t','k','Escape');click('codex');assert 'install the agent CLI first' in screen(),screen();capture('missing')
  for w,h in [(80,24),(40,16),(30,16),(150,40)]:
   tm('resize-window','-t','k','-x',str(w),'-y',str(h))
   assert 'Check again' in screen(),screen()
   if w==80:capture('compact-connect')
  tm('send-keys','-t','k','Escape');click('claude')
  assert 'Who works with you?' not in screen(),screen()
  assert (bin/'calls').read_text().count('auth login --claudeai') == 2
  assert '✻ claude │' in screen(),screen()
  keys('show me');assert 'show me' in screen(),screen()
  click('+ new');assert 'Who works with you?' in screen(),screen();click('esc back to your rooms')
  assert 'show me' in screen(),screen();capture('ready')
  tm('send-keys','-t','k','C-u');keys('/close');tm('send-keys','-t','k','Enter')
  assert 'Who works with you?' in screen(),screen()
  keys('/new claude');tm('send-keys','-t','k','Enter')
  assert '✻ claude │' in screen(),screen()
  (bin/'delay').touch()
  click('+ new');click('claude');tm('send-keys','-t','k','Escape')
  time.sleep(2.2)
  assert 'Who works with you?' in screen(),screen()
  click('esc back to your rooms');click('+ new');click('claude')
  time.sleep(2.2)
  assert '✻ claude │' in screen() and 'Who works with you?' not in screen(),screen()
  assert (bin/'calls').read_text().count('auth login --claudeai') == 2
  print('PASS pending detection starts automatically, back cancels pending launch, one-click reuse without another login, last-room close, optional slash startup, missing CLI, signed out, failed login and retry, native login terminal takeover and return, refreshed subscription status, responsive layout 30/40/80/150 columns, start, return with draft')
 finally:sp.run([tmux,'-L',server,'kill-server'],capture_output=True)
