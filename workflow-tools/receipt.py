"""Fail closed before packaging and again before exposing verified files."""
import hashlib,json,subprocess
from pathlib import Path
def git(*a):return subprocess.check_output(['git',*a])
def sha(b):return hashlib.sha256(b).hexdigest()
path='workflow-tools/review263.json'
r=json.loads(git('show','HEAD:'+path))
records=git('ls-tree','-r','-z','HEAD').split(b'\0')
payload=b'\0'.join(x for x in records if not x.endswith(b'\t'+path.encode()))
if r['version']!='2.63' or r['evidence']!='e9b58bc5bb8362f528a147fa88af028cef86157c87ceccad963b25e2020192d2' or sha(payload)!=r['inventory'] or sha(Path('workflow-tools/reviewed-runtime.txt').read_bytes())!=r['runtime']:
 raise ValueError('Stale release inputs')
if any(Path(p).exists() for p in ('Local.xcconfig','iphone/Local.xcconfig')) or git('diff','--name-only','HEAD','--','src','iphone','workflow-tools','codemagic.yaml','Cargo.lock','Cargo.toml'):
 raise ValueError('Unreviewed build overrides')
print('Reviewed 2.63 source and evidence', r['windows'],r['evidence'])

