"""Read the final archive, including resources and linked executable, before upload."""
from pathlib import Path
from zipfile import ZipFile
from io import BytesIO
from hashlib import sha256
import sys,plistlib,subprocess,json,re,struct

def check(ok,msg):
 if not ok:raise ValueError(msg)
def embedded(read):
 return {path:read(path) for path in ('Options.txt','Games/README.txt','dylibs/libgcc_s.1.dylib','dylibs/libsqlite3.dylib','dylibs/libstdc++.6.0.9.dylib','dylibs/libxml2.2.dylib','dylibs/libz.1.2.3.dylib')}
def fonts(repo,commit):
 def git(*args):return subprocess.check_output(['git','-C',repo,*args])
 paths=git('ls-tree','-r','--name-only',commit,'touchHLE_fonts').decode().splitlines()
 return {Path(path).name:git('show',commit+':'+path) for path in paths if path.endswith(('.ttf','.otf'))}
def validate(data,defaults,commit,run,version,resources,face_files):
 check(re.fullmatch('[0-9a-f]{40}',commit) and run.isdigit(),'bad source identity')
 with ZipFile(BytesIO(data)) as z:
  paths=z.namelist()
  check(len(paths)==len(set(paths)) and z.testzip() is None,'duplicate or unreadable files')
  prefix='Payload/iDared 32bit.app/'
  shipped={path[len(prefix+'Fonts/'):]:z.read(path) for path in paths if path.startswith(prefix+'Fonts/') and path.endswith(('.ttf','.otf'))}
  check(bool(face_files) and shipped==face_files,'font files differ')
  info=plistlib.loads(z.read(prefix+'Info.plist'))
  check(info['CFBundleShortVersionString']==version and info['CFBundleIdentifier']=='com.bookieart1.idared32bit.dev','version or bundle')
  check(z.read(prefix+'DefaultOptions.txt')==defaults,'shipped defaults differ')
  check(prefix+'embedded.mobileprovision' not in paths and not any(f.lower().endswith('.ipa') for f in paths),'unexpected payload')
  exe=z.read(prefix+info['CFBundleExecutable'])
  check(struct.unpack_from('<II',exe)==(0xfeedfacf,0x0100000c),'expected ARM64')
  check(set(resources)==set(embedded(lambda _:None)),'incomplete embedded inputs')
  for path,content in resources.items():
   check(content and content in exe,'missing embedded resource '+path)
  if version=='2.61':
   check(commit=='51ab682b62f6763da1ad3f53442d7fb93948812b' and sha256(data).hexdigest()=='341bd3afbfd29a746f151083f83ff3ac8d7270f2c2319d716f97b727a2b26a01','wrong historical artifact')
  else:
   check(commit.encode() in exe,'missing full revision')
  for marker in [run,'display-trace swap=','display diagnostic enabled',version]:
   check(marker.encode() in exe,'missing executable evidence '+marker)
  check(b'--phase1=' not in exe,'desktop harness linked')
  if version=='2.62':
   check(b'guest_quanta=' in exe,'missing scheduler measurement')
   check(b'drained_pending=' in exe,'missing refill counters')
   for marker in [b'EAGL composite source',b'EAGL composite upload',b'icons-released',b'model-ready',b'controller-ready',b'first-visible',b'display-trace compatibility',b'display-trace resolved',b'display-trace launch-storage',b'display-trace color-target',b'display-trace graphics palette=',b'desktop_trials=',b'gl_ignore=',b'clear_stack=',b'renderer_request=',b'locale_override=',b'began-rejected-exclusive',b'icon-source-ready',b'termination-error',b'termination-timeout',b'game-output route=',b'game-audio starts=',b'game-audio-end starts=',b'game-pacing-end process_ms=']:
    check(marker in exe,'review feature presence '+marker.decode())
  return dict(version=version,source=commit,run=run,ipa=sha256(data).hexdigest(),binary=sha256(exe).hexdigest(),defaults=sha256(defaults).hexdigest())
if __name__=='__main__':
 file,commit,run,version=sys.argv[1:]
 check(version=='2.62','update marker expectations before next release')
 check(subprocess.check_output(['git','rev-parse','HEAD']).decode().strip()==commit,'checkout')
 expected=subprocess.check_output(['git','show',commit+':touchHLE_default_options.txt'])
 print(json.dumps(validate(Path(file).read_bytes(),expected,commit,run,version,embedded(lambda path:subprocess.check_output(['git','show',commit+':'+path])),fonts('.',commit))))
