# SPDX-License-Identifier: GPL-3.0-or-later
"""Run from the Rust project with paths to both headless Linux binaries."""
import os,tempfile,socket,subprocess,pathlib,json,time,sys,struct
def port():
 with socket.socket() as s:
  s.bind(('127.0.0.1',0))
  return s.getsockname()[1]
with tempfile.TemporaryDirectory() as d:
 p=pathlib.Path(d); root=p/'root'; title=root/'Fixture'; (title/'sce_sys').mkdir(parents=True)
 (title/'sce_sys/param.json').write_text('{"titleId":"PPSA12345"}')
 (title/'eboot.bin').write_bytes(b'boot')
 (title/'ampr_zstd.index').write_bytes(b'AMPRZPK1'+bytes(120))
 (title/'data.pak').write_bytes(bytes(64)+b'abcd'+bytes(256))
 (root/'Game.FPKG').write_bytes(b'\x7fCNT'+bytes(60)+b'UP0001-PPSA54321_00-TEST'.ljust(36,b'\0'))
 env=dict(os.environ);procs=[]
 try:
  for ver,binary in zip(['1','5'],sys.argv[1:3],strict=True):
   n=port();env['MONKEY_V'+ver+'_PORT']=str(n)
   config=p/(ver+'.json')
   config.write_text(json.dumps(dict(roots=[dict(path=str(root),alias='')],bind='127.0.0.1',port=n,allowed=['127.0.0.1'],cache_mib=8,prefetch_mib=0,adaptive=True,connections=8,depth=5,memory_guard=False,reserve_mib=512)))
   proc=subprocess.Popen([str(pathlib.Path(binary).resolve()),'--config',str(config),'--no-ui'],cwd=d,env=dict(env,MONKEY_LEARNING_DIR=str(p/('learn'+ver)),MONKEY_LEARNING='active'));procs.append(proc)
   for i in range(100):
    if proc.poll()!=None:raise Exception('server exited')
    try:socket.create_connection(('127.0.0.1',n),1).close();break
    except OSError:time.sleep(.02)
   with socket.create_connection(('127.0.0.1',n),2) as s:
    path=b'Game.FPKG';s.sendall(struct.pack('!4sIIQII',b'BNP2',3,1,0,len(path),4)+path)
    assert struct.unpack('!4sIIQI',s.makefile('rb').read(24))[1]!=0
  env['MONKEY_GO_FIXTURE_PORT']=str(n)
  env['MONKEY_V5_BINARY']=str(pathlib.Path(binary).resolve())
  sys.exit(subprocess.call(['cargo','test','--locked','--no-fail-fast']+sys.argv[3:],env=env))
 finally:
  for proc in procs:proc.terminate();proc.wait()
