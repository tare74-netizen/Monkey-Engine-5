#!/usr/bin/env python3
"""Explicit integration test of the generated-data backend, not console runtime."""
import subprocess
import hashlib
import struct
import zlib
import tempfile
import unittest
from pathlib import Path
from local_ui import translate, decode_response

BINARY=Path(__file__).resolve().parents[1]/"target/release/examples/local_ui_backend"

def ordinary_archive(directory,payload):
    """Minimal synthetic one-member RAW archive in the documented format."""
    directory.mkdir()
    def u32(b,at,value): struct.pack_into("<I",b,at,value)
    def u64(b,at,value): struct.pack_into("<Q",b,at,value)
    def fnv(name):
        h=14695981039346656037
        for c in name.lower():
            h=((h^c)*1099511628211)&((1<<64)-1)
        return h
    archive_id=b"ordinary-fixture"
    volume=bytearray(64)
    volume[:8]=b"AMPRZDT1"
    for at,v in [(8,1),(12,64),(20,1)]: u32(volume,at,v)
    volume[24:40]=archive_id
    u64(volume,40,len(payload))
    u32(volume,60,zlib.crc32(volume))
    volume.extend(payload)
    volume_path=directory/"ampr_zstd-000.pak"
    volume_path.write_bytes(volume)
    name=b"data.bin"
    body=bytearray(32)
    u64(body,0,fnv(name));u64(body,8,len(payload))
    struct.pack_into("<H",body,24,len(name))
    body.extend(struct.pack("<Q",64|((len(payload)-1)<<44)))
    body.extend(struct.pack("<Q",len(volume)))
    body.extend(name)
    header=bytearray(128)
    header[:8]=b"AMPRZPK1"
    u32(header,8,1);u32(header,12,128);header[16]=18;header[17]=3;u32(header,20,1)
    header[24:40]=archive_id
    for at,v in [(40,1),(48,1),(56,128),(64,160),(72,168),(80,176),(88,len(name)),(96,len(payload))]:
        u64(header,at,v)
    crc=zlib.crc32(header)
    u32(header,112,zlib.crc32(body));u32(header,116,crc)
    index=directory/"ampr_zstd.index"
    index.write_bytes(header+body)
    return index,volume_path

class Backend(unittest.TestCase):
    def setUp(self):
        if not BINARY.is_file():
            self.fail("Build first: cargo build --locked --release --example local_ui_backend")
        self.temp=tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root=Path(self.temp.name)/"source"
        self.root.mkdir()
        for i in range(35):
            (self.root/f"file-{i:02}.txt").write_bytes(str(i).encode())
        self.dest=Path(self.temp.name)/"inventory"
        self.process=subprocess.Popen([str(BINARY),"--inventory-root",str(self.root),"--inventory-dest",str(self.dest)],stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,text=True,bufsize=1)
        self.addCleanup(self.close_backend)
        self.assertEqual(self.process.stdout.readline().strip(),"OK ready")

    def close_backend(self):
        p=self.process
        try:
            if p.poll() is None:
                p.stdin.write("quit\n")
                p.stdin.flush()
                p.wait(timeout=5)
        except (OSError,subprocess.TimeoutExpired):
            p.kill()
            p.wait()
        finally:
            p.stdin.close()
            p.stdout.close()

    def call(self,action,**fields):
        self.process.stdin.write(translate({"action":action,**fields})+"\n")
        self.process.stdin.flush()
        return decode_response(action,self.process.stdout.readline().rstrip("\r\n"))

    def test_archive_catalogue_selection_and_modes(self):
        self.close_backend()
        first,volume=ordinary_archive(self.root/"first",b"ordinary data for the first archive")
        second,_=ordinary_archive(self.root/"second",b"independent second archive")
        packed=volume.read_bytes()
        digest=hashlib.sha256(packed).hexdigest()
        copies=[Path(self.temp.name)/f"copy-{i}" for i in range(2)]
        for path in copies: path.write_bytes(packed)
        command=[str(BINARY),"--inventory-root",str(self.root),"--inventory-dest",str(self.dest),
                 "--archive",str(first),"--volume-digest","0:"+digest]
        for path in copies: command.extend(["--volume-copy","0:"+str(path)])
        self.process=subprocess.Popen(command,stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True,bufsize=1)
        self.assertEqual(self.process.stdout.readline().strip(),"OK ready")
        catalogue=self.call("archive-library")
        self.assertEqual(catalogue["count"],2)
        generation=catalogue["generation"]
        entries=self.call("archive-library-page",generation=generation,start=0)["entries"]
        ids={entry["path"]:entry["ordinal"] for entry in entries}
        self.call("archive-open",generation=generation,ordinal=ids[str(first)])
        self.assertEqual(self.call("archive-prepare")["mapped_files"],"1")
        self.assertEqual(self.call("archive-select",ordinal=0)["mode"],"multi")
        self.assertEqual(self.call("archive-mode",ordinal=0)["mode"],"multi")
        self.assertEqual(self.call("archive-read",ordinal=0,offset=0,length=8)["bytes"],"8")
        self.call("archive-profile",automatic=False,reconnect=False,dual_ram=False,
                  learning=False,assistance=False,local_baseline=False)
        self.call("archive-prepare")
        old=self.call("archive-select",ordinal=0)
        self.assertEqual(old["packed_ram"],"0")
        self.assertEqual(old["learning_enabled"],"0")
        self.call("archive-open",generation=generation,ordinal=ids[str(second)])
        with self.assertRaises(ValueError): self.call("archive-mode",ordinal=0)
        self.call("archive-prepare")
        fresh=self.call("archive-select",ordinal=0)
        self.assertEqual(fresh["mode"],"geometry")
        self.assertGreater(int(fresh["packed_ram"]),0)
        self.assertEqual(fresh["learning_enabled"],"1")
        updated=self.call("archive-library")
        self.assertGreater(updated["generation"],generation)
        with self.assertRaises(ValueError): self.call("archive-open",generation=generation,ordinal=0)
        self.assertEqual(volume.read_bytes(),packed)

    def test_optional_diagnostics_load_unload_and_revision_reports(self):
        self.close_backend()
        first,volume=ordinary_archive(self.root/"first",b"ordinary diagnostic data")
        digest=hashlib.sha256(volume.read_bytes()).hexdigest()
        self.process=subprocess.Popen([str(BINARY),"--archive",str(first),"--volume-digest","0:"+digest],stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True,bufsize=1)
        self.assertEqual(self.process.stdout.readline().strip(),"OK ready")
        maps=Path(f"/proc/{self.process.pid}/maps")
        self.assertEqual(self.call("diagnostics-status"),{"state":"off","allocated_bytes":0,"reports":0})
        self.assertNotIn("monkey-diagnostics.so",maps.read_text())
        self.call("archive-prepare");self.call("archive-select",ordinal=0)
        self.call("archive-read",ordinal=0,offset=0,length=8)
        self.assertEqual(self.call("diagnostics-status")["reports"],0)
        self.assertTrue(self.call("diagnostics-config",enabled=True)["enabled"])
        self.assertIn("monkey-diagnostics.so",maps.read_text())
        self.call("archive-read",ordinal=0,offset=0,length=8)
        state=self.call("diagnostics-status")
        self.assertGreater(state["allocated_bytes"],0);self.assertEqual(state["reports"],1)
        r=self.call("diagnostics-report",index=0)
        self.assertEqual(r["stages"]["preview_delivery"]["bytes"],"8")
        # A cache-only repeat is not counted as another worker decode.
        self.assertIn(r["stages"]["batch_processing"]["samples"],("0","1"))
        self.assertEqual(len(r["revision"]),64)
        self.assertEqual(r["generation"],self.call("application-status")["generation"])
        self.call("diagnostics-config",enabled=True)
        self.assertEqual(self.call("diagnostics-report",index=0),r)
        self.assertTrue(self.call("diagnostics-reset")["reset"])
        self.assertEqual(self.call("diagnostics-status")["reports"],0)
        self.call("archive-read",ordinal=0,offset=0,length=8)
        learning=self.call("status")["learning_reads"]
        self.assertFalse(self.call("diagnostics-config",enabled=False)["enabled"])
        self.assertNotIn("monkey-diagnostics.so",maps.read_text())
        self.assertEqual(self.call("diagnostics-status"),{"state":"off","allocated_bytes":0,"reports":0})
        self.assertEqual(self.call("status")["learning_reads"],learning)
        with self.assertRaises(ValueError):self.call("diagnostics-report",index=0)
        self.call("diagnostics-config",enabled=True)
        self.assertEqual(self.call("diagnostics-status")["reports"],0)
        self.call("diagnostics-config",enabled=False)
        self.assertNotIn("monkey-diagnostics.so",maps.read_text())

    def test_scan_depth_and_cancel(self):
        shallow,_=ordinary_archive(self.root/"first",b"shallow fixture")
        deep=self.root/"a"/"b";deep.mkdir(parents=True)
        ordinary_archive(deep/"third",b"deep fixture")
        self.assertEqual(self.call("scan-depth"),{"depth":5})
        self.assertEqual(self.call("scan-report"),{"state":"unscanned"})
        self.call("scan-depth",depth=1)
        self.assertEqual(self.call("archive-library")["count"],1)
        report=self.call("scan-report")
        self.assertEqual(report["depth"],1)
        self.assertEqual(report,self.call("scan-report"))
        self.call("scan-depth",depth=5)
        self.assertEqual(self.call("scan-report"),report)
        generation=self.call("archive-library")["generation"]
        self.assertEqual(self.call("scan-report")["depth"],5)
        self.assertEqual(self.call("archive-library-page",generation=generation,start=0)["total"],2)
        self.assertEqual(self.call("cancel-queued"),{"candidates":0,"advice":0})
        self.call("maintenance",enabled=True)
        with self.assertRaises(ValueError):self.call("archive-library")
        with self.assertRaises(ValueError):self.call("scan-depth",depth=2)
        self.call("maintenance",enabled=False)
        self.assertTrue(shallow.is_file())

    def test_package_catalogue(self):
        package=self.root/"sample.pkg"
        bad=self.root/"unknown.fpkg"
        data=bytearray(0x164)
        data[:4]=b"\x7fFIH"
        struct.pack_into("<Q",data,0x58,0x100)
        data[0x100:0x104]=b"\x7fCNT"
        content=b"EP0000-PPSA12345_00-TEST000000000000"
        data[0x140:0x140+len(content)]=content
        package.write_bytes(data)
        bad.write_bytes(b"unknown")
        generation=self.call("archive-library")["generation"]
        self.assertEqual(self.call("package-library",generation=generation)["count"],2)
        entries=self.call("package-page",generation=generation,start=0)["entries"]
        first=next(e for e in entries if e["format"]=="pkg")
        other=next(e for e in entries if e["format"]=="fpkg")
        self.assertEqual(first["title_id"],"PPSA12345")
        self.assertEqual(other["container"],"unknown")
        self.assertEqual(self.call("package-status",generation=generation,ordinal=first["ordinal"])["state"],"header-matched")
        self.assertEqual(self.call("package-status",generation=generation,ordinal=other["ordinal"])["state"],"unreadable")
        package.write_bytes(b"changed")
        self.assertEqual(self.call("package-status",generation=generation,ordinal=first["ordinal"])["state"],"changed")
        bad.write_bytes(b"longer invalid header")
        self.assertEqual(self.call("package-status",generation=generation,ordinal=other["ordinal"])["state"],"changed")
        package.unlink()
        self.assertEqual(self.call("package-status",generation=generation,ordinal=first["ordinal"])["state"],"missing")
        self.call("archive-library")
        with self.assertRaises(ValueError): self.call("package-page",generation=generation,start=0)

    def test_title_library_sources(self):
        import json
        def sidecar(root):
            sys=root/"sce_sys"
            sys.mkdir()
            (sys/"param.json").write_text(json.dumps({"titleId":"PPSA12345","contentVersion":"01.001.000",
                "localizedParameters":{"en-US":{"titleName":"Sample title"}}}))
            (root/"eboot.bin").write_bytes(b"synthetic placeholder")
        index,_=ordinary_archive(self.root/"packed",b"ordinary content")
        sidecar(index.parent)
        loose=self.root/"folder"
        loose.mkdir()
        sidecar(loose)
        self.close_backend()
        self.process=subprocess.Popen([str(BINARY),"--ssd-root",str(self.root),"--usb-root",str(loose)],
            stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True,bufsize=1)
        self.assertEqual(self.process.stdout.readline().strip(),"OK ready")
        catalogue=self.call("archive-library")
        generation=catalogue["generation"]
        self.assertEqual(catalogue["count"],1)
        packed=self.call("archive-library-page",generation=generation,start=0)["entries"][0]
        self.assertEqual((packed["title_id"],packed["title_name"],packed["location"]),
            ("PPSA12345","Sample title","ssd"))
        self.assertEqual(self.call("folder-library",generation=generation)["count"],1)
        folder=self.call("folder-page",generation=generation,start=0)["entries"][0]
        self.assertEqual((folder["title_id"],folder["title_name"],folder["location"]),
            ("PPSA12345","Sample title","usb"))
        self.assertEqual(self.call("folder-status",generation=generation,ordinal=0)["state"],"present")
        self.assertEqual(self.call("title-icon",kind="folder",generation=generation,ordinal=0),{"image":None})
        self.assertEqual(self.call("application-status"),{"preview":"closed","generation":"0","native":"unavailable"})
        self.call("archive-open",generation=generation,ordinal=0)
        self.assertEqual(self.call("application-status")["preview"],"selected")
        self.call("archive-prepare")
        self.assertEqual(self.call("application-status"),{"preview":"prepared","generation":"1","native":"unavailable"})
        self.call("archive-prepare")
        self.assertEqual(self.call("application-status")["generation"],"1")
        self.call("archive-close")
        self.assertEqual(self.call("application-status"),{"preview":"closed","generation":"2","native":"unavailable"})
        self.call("archive-close")
        self.assertEqual(self.call("application-status")["generation"],"2")
        self.assertFalse(self.call("archive-info")["configured"])
        with self.assertRaises(ValueError): self.call("archive-select",ordinal=0)
        self.assertEqual((loose/"eboot.bin").read_bytes(),b"synthetic placeholder")
        self.call("archive-library")
        with self.assertRaises(ValueError): self.call("folder-status",generation=generation,ordinal=0)

    def test_network_catalogue_loopback(self):
        import json
        import socketserver
        import threading
        from local_ui import NetworkLibrary
        files={"Games/A/ampr_zstd.index":b"AMPRZPK1"+bytes(120),
               "Games/A/sce_sys/param.json":json.dumps({"titleId":"PPSA12345","titleName":"Network sample"}).encode()}
        class Peer(socketserver.StreamRequestHandler):
            def handle(self):
                while True:
                    h=self.rfile.read(28)
                    if len(h)!=28: return
                    magic,op,rid,offset,np,n=struct.unpack("!4sIIQII",h)
                    if magic!=b"BNP2": return
                    path=self.rfile.read(np).decode()
                    status=0;size=0;data=b""
                    if op==1:
                        data=json.dumps([{"path":p,"size":len(v)} for p,v in files.items()]).encode()
                    elif path not in files: status=2
                    elif op in (2,3):
                        size=len(files[path])
                        if op==3: data=files[path][offset:offset+n]
                    else: status=3
                    self.wfile.write(struct.pack("!4sIIQI",b"BNP2",status,rid,size,len(data))+data)
        with socketserver.ThreadingTCPServer(("127.0.0.1",0),Peer) as server:
            server.daemon_threads=True
            thread=threading.Thread(target=server.serve_forever,daemon=True);thread.start()
            try:
                network=NetworkLibrary(self.process)
                cfg={"action":"network-config","enabled":True,"host":"127.0.0.1","port":server.server_address[1],"root":"Games"}
                network.handle(cfg)
                status=network.handle({"action":"network-scan"})
                self.assertEqual(status["count"],1)
                generation=status["generation"]
                page=network.handle({"action":"network-page","generation":generation,"start":0})
                self.assertEqual(page["entries"][0]["title_id"],"PPSA12345")
                self.assertEqual(page["entries"][0]["format"],"zstd")
                self.assertEqual(network.handle({"action":"network-inspect","generation":generation,"ordinal":0}),page["entries"][0])
                network.handle({**cfg,"enabled":False})
                with self.assertRaises(ValueError): network.handle({"action":"network-page","generation":generation,"start":0})
                self.assertEqual(self.call("archive-library")["count"],0)
            finally:
                server.shutdown();thread.join()

    def test_automatic_replicas_and_assistance(self):
        import json
        import socketserver
        import threading
        import shutil
        from local_ui import NetworkLibrary
        index,volume=ordinary_archive(self.root/"first",b"ordinary immutable cache fixture")
        second=self.root/"second"
        shutil.copytree(index.parent,second)
        cache=Path(self.temp.name)/"cache"
        subprocess.run([str(BINARY.parents[1]/"banana-cache"),"init",str(cache),"1048576"],check=True,capture_output=True)
        self.close_backend()
        self.process=subprocess.Popen([str(BINARY),"--ssd-root",str(index.parent),"--usb-root",str(second),"--cache",str(cache)],
            stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True,bufsize=1)
        self.assertEqual(self.process.stdout.readline().strip(),"OK ready")
        files={"Games/A/"+index.name:index.read_bytes(),"Games/A/"+volume.name:volume.read_bytes(),
            "Games/A/sce_sys/param.json":json.dumps({"titleId":"PPSA12345","titleName":"Sample"}).encode()}
        class Peer(socketserver.StreamRequestHandler):
            def handle(self):
                while True:
                    h=self.rfile.read(28)
                    if len(h)!=28:return
                    magic,op,rid,offset,np,n=struct.unpack("!4sIIQII",h)
                    if magic!=b"BNP2":return
                    path=self.rfile.read(np).decode()
                    status=0;size=0;data=b""
                    if op==1:
                        data=json.dumps([{"path":p,"size":len(v)} for p,v in files.items()]).encode()
                    elif path not in files:status=2
                    elif op in (2,3):
                        size=len(files[path])
                        if op==3:data=files[path][offset:offset+n]
                    else:status=3
                    self.wfile.write(struct.pack("!4sIIQI",b"BNP2",status,rid,size,len(data))+data)
        with socketserver.ThreadingTCPServer(("127.0.0.1",0),Peer) as server:
            server.daemon_threads=True
            thread=threading.Thread(target=server.serve_forever,daemon=True);thread.start()
            try:
                local=self.call("archive-library")
                entries=self.call("archive-library-page",generation=local["generation"],start=0)["entries"]
                ids={e["location"]:e["ordinal"] for e in entries}
                self.call("archive-open",generation=local["generation"],ordinal=ids["ssd"])
                self.call("archive-profile",automatic=True,reconnect=True,dual_ram=False,learning=True,assistance=True,local_baseline=True)
                self.call("archive-candidate-local",generation=local["generation"],ordinal=ids["usb"])
                network=NetworkLibrary(self.process)
                network.handle({"action":"network-config","enabled":True,"host":"127.0.0.1","port":server.server_address[1],"root":"Games"})
                remote=network.handle({"action":"network-scan"})
                network.handle({"action":"network-candidate","generation":remote["generation"],"ordinal":0})
                self.call("archive-prepare")
                selected=self.call("archive-select",ordinal=0)
                self.assertEqual(selected["mode"],"single")
                self.assertEqual(self.call("archive-title-sources"),{"mode":"single","referenced":1,"verified":1,"available":1,"pending":2,"missing_copies":0})
                self.assertEqual(selected["packed_ram"],"0")
                self.assertEqual(selected["learning_enabled"],"1")
                self.assertEqual(self.call("archive-copies",ordinal=0)["pending"],2)
                # Reapplying unchanged settings and known candidates is a no-op.
                self.call("archive-profile",automatic=True,reconnect=True,dual_ram=False,learning=True,assistance=True,local_baseline=True)
                self.call("archive-candidate-local",generation=local["generation"],ordinal=ids["usb"])
                self.assertEqual(self.call("archive-copies",ordinal=0)["pending"],2)
                # Start a candidate check before cancelling it.
                self.assertEqual(self.call("archive-refresh",ordinal=0)["refresh"],"checking")
                self.assertEqual(self.call("cancel-queued")["candidates"],2)
                self.assertEqual(self.call("archive-copies",ordinal=0)["pending"],0)
                self.assertEqual(self.call("archive-mode",ordinal=0)["mode"],"single")
                # Explicit member preparation can propose the configured
                # siblings again; cancellation is not a permanent source ban.
                self.call("archive-select",ordinal=0)
                for _ in range(16):
                    mode=self.call("archive-refresh",ordinal=0)["mode"]
                    if mode=="multi":break
                self.assertEqual(mode,"multi")
                self.assertEqual(self.call("archive-title-sources")["mode"],"multi")
                self.assertEqual(len(self.call("archive-copies",ordinal=0)["copies"]),3)
                self.assertEqual(self.call("archive-read",ordinal=0,offset=0,length=8)["bytes"],"8")
                # Failed candidate does not replace the old verified session.
                status=self.call("status")
                self.assertEqual(status["configured_ram_bytes"],8*1024*1024)
                self.assertEqual(status["ram_capacity_bytes"],status["configured_ram_bytes"])
                self.assertLessEqual(status["ram_used_bytes"],status["ram_capacity_bytes"])
                old_learned=status["learning_reads"]
                old_runtime=self.call("application-status")
                old_generation=int(old_runtime["generation"])
                self.assertEqual(old_runtime["preview"],"prepared")
                other=second/volume.name
                backup=other.read_bytes()
                other.write_bytes(backup[:64]+b"x"+backup[65:])
                with self.assertRaises(ValueError):
                    self.call("archive-switch-local",generation=local["generation"],ordinal=ids["usb"])
                self.assertEqual(self.call("archive-switch-status"),{"verified":True,"blocked":False,"ordinal":0})
                self.assertEqual(self.call("application-status"),old_runtime)
                self.assertEqual(self.call("home-status"),{"state":"unavailable","ownership":"none","generation":0})
                self.call("maintenance",enabled=True)
                with self.assertRaises(ValueError):self.call("archive-switch-local",generation=local["generation"],ordinal=ids["usb"])
                self.call("maintenance",enabled=False)
                self.assertEqual(self.call("status")["learning_reads"],old_learned)
                other.write_bytes(backup)
                self.assertEqual(self.call("archive-switch-local",generation=local["generation"],ordinal=ids["usb"])["format"],"zstd")
                self.assertEqual(self.call("application-status")["generation"],str(old_generation+1))
                self.assertEqual(self.call("status")["learning_reads"],old_learned)
                self.assertEqual(network.handle({"action":"network-switch","generation":remote["generation"],"ordinal":0}),{"format":"zstd"})
                self.assertEqual(self.call("application-status")["generation"],str(old_generation+2))
                self.assertEqual(self.call("status")["learning_reads"],old_learned)
                self.assertEqual(self.call("archive-switch-local",generation=local["generation"],ordinal=ids["ssd"])["format"],"zstd")
                self.assertEqual(self.call("application-status")["generation"],str(old_generation+3))
                for _ in range(16):
                    if self.call("archive-refresh",ordinal=0)["mode"]=="multi":break
                self.assertEqual(self.call("archive-title-sources")["mode"],"multi")
                self.assertGreater(self.call("status")["learning_reads"],0)
                self.assertEqual(self.call("archive-assist",ordinal=0,offset=0,length=8)["written"],1)
                self.assertEqual(self.call("archive-title-cache-status"),{"available":True,"blocks":1,"present":1})
                self.assertEqual(self.call("archive-bitmap-status"),{"bytes":1})
                self.assertTrue(self.call("archive-compact-state")["changed"])
                self.assertEqual(self.call("archive-title-cache-status")["present"],1)
                flags=dict(automatic=True,reconnect=True,dual_ram=False,learning=True,assistance=True,local_baseline=True,server_assistance=False)
                self.assertEqual(self.call("title-profile-get",title_id="PPSA12345"),{"state":"missing"})
                self.assertEqual(self.call("title-profile-set",title_id="PPSA12345",**flags),{"state":"saved"})
                self.assertEqual(self.call("title-profile-get",title_id="PPSA12345"),{"state":"saved","profile":flags})
                self.assertEqual(self.call("title-playgo-get",title_id="PPSA12345"),{"enabled":True,"storage_available":True,"applied":False})
                self.assertEqual(self.call("title-playgo-set",title_id="PPSA12345",enabled=False),{"enabled":False,"storage_available":True,"applied":False})
                self.assertEqual(self.call("title-playgo-get",title_id="PPSA12345")["enabled"],False)
                self.assertTrue(self.call("title-playgo-get",title_id="PPSA54321")["enabled"])
                self.assertEqual(self.call("title-profile-get",title_id="PPSA12345"),{"state":"saved","profile":flags})
                self.assertTrue((cache/"title-profiles.v1").is_file())
                self.assertFalse(any((cache/"mirror").glob("*/mirror.map")))
                self.call("clear")
                self.assertEqual(self.call("archive-read",ordinal=0,offset=0,length=8)["disk_hits"],"1")
                self.call("maintenance",enabled=True)
                self.assertTrue(self.call("guard-status")["maintenance_blocked"])
                self.assertEqual(self.call("archive-refresh",ordinal=0)["refresh"],"paused")
                self.assertEqual(self.call("archive-idle-refresh",ordinal=0)["refresh"],"paused")
                with self.assertRaises(ValueError):self.call("archive-rebuild-state")
                with self.assertRaises(ValueError):self.call("archive-rebuild-all-state")
                with self.assertRaises(ValueError):self.call("archive-assist",ordinal=0,offset=0,length=8)
                self.call("pressure",enabled=True)
                self.call("maintenance",enabled=False)
                self.assertTrue(self.call("guard-status")["maintenance_blocked"])
                with self.assertRaises(ValueError):self.call("archive-assist",ordinal=0,offset=0,length=8)
                with self.assertRaises(ValueError):self.call("archive-rebuild-state")
                with self.assertRaises(ValueError):self.call("archive-reclaim-state")
                self.assertEqual(self.call("archive-refresh",ordinal=0)["refresh"],"paused")
                self.call("pressure",enabled=False)
                self.assertEqual(self.call("archive-rebuild-all-state"),{"titles":1})
                self.assertEqual(self.call("archive-rebuild-all-state"),{"titles":0})
                self.assertEqual(self.call("archive-rebuild-state"),{"state":"rebuilt"})
                self.assertEqual(self.call("archive-title-cache-status")["present"],0)
                self.assertEqual(self.call("archive-read",ordinal=0,offset=0,length=8)["source_reads"],"1")
                self.assertTrue(any((cache/"title-state").glob("*/*.data")))
                self.assertGreater(int(self.call("archive-reclaim-state")["released_bytes"]),0)
                self.assertFalse(any((cache/"title-state").glob("*/*.data")))
                self.assertEqual(self.call("archive-reclaim-state")["released_bytes"],"0")
                learned=self.call("status")["learning_reads"]
                self.assertGreater(learned,0)
                self.call("archive-close")
                profiles=list(cache.glob("learning-*.v1"))
                self.assertEqual(len(profiles),1)
                self.assertEqual(self.call("status")["learning_reads"],0)
                self.call("archive-open",generation=local["generation"],ordinal=ids["ssd"])
                self.call("archive-profile",automatic=False,reconnect=False,dual_ram=False,learning=True,assistance=False,local_baseline=True)
                self.call("archive-prepare")
                self.call("archive-select",ordinal=0)
                self.assertEqual(self.call("status")["learning_reads"],learned)
                self.assertEqual(self.call("archive-idle-refresh",ordinal=0)["refresh"],"none")
                self.call("archive-close")
                self.assertEqual(self.call("archive-bitmap-status"),{"bytes":0})
                self.assertEqual(volume.read_bytes(),files["Games/A/"+volume.name])
                # Network-only primary is a real archive session, not a local
                # catalogue alias. First select geometry without a baseline.
                net_open={"action":"network-open","generation":remote["generation"],"ordinal":0}
                self.assertEqual(network.handle(net_open),{"format":"zstd"})
                self.call("archive-profile",automatic=False,reconnect=True,dual_ram=False,learning=True,assistance=False,local_baseline=False)
                self.call("archive-prepare")
                self.assertEqual(self.call("archive-select",ordinal=0)["mode"],"geometry")
                with self.assertRaises(ValueError):self.call("archive-read",ordinal=0,offset=0,length=8)
                self.call("archive-profile",automatic=False,reconnect=True,dual_ram=False,learning=True,assistance=False,local_baseline=True)
                self.call("archive-prepare")
                self.assertEqual(self.call("archive-select",ordinal=0)["mode"],"single")
                copies=self.call("archive-copies",ordinal=0)["copies"]
                self.assertEqual(len(copies),1)
                self.assertTrue(copies[0]["network"])
                self.assertEqual(self.call("archive-read",ordinal=0,offset=0,length=8)["bytes"],"8")
                # Select LAN as primary with a verified local USB replica.
                self.call("archive-profile",automatic=True,reconnect=True,dual_ram=False,learning=True,assistance=False,local_baseline=True)
                self.call("archive-candidate-local",generation=local["generation"],ordinal=ids["usb"])
                self.call("archive-prepare")
                self.assertEqual(self.call("archive-select",ordinal=0)["mode"],"single")
                for _ in range(16):
                    mode=self.call("archive-idle-refresh",ordinal=0)["mode"]
                    if mode=="dual":break
                self.assertEqual(mode,"dual")
                self.assertEqual(self.call("archive-read",ordinal=0,offset=0,length=8)["bytes"],"8")
                with self.assertRaises(ValueError):
                    network.handle({**net_open,"generation":remote["generation"]+1})
                network.handle({"action":"network-config","enabled":False,"host":"127.0.0.1","port":server.server_address[1],"root":"Games"})
                with self.assertRaises(ValueError):self.call("archive-read",ordinal=0,offset=0,length=8)
                self.assertEqual(volume.read_bytes(),files["Games/A/"+volume.name])
            finally:
                server.shutdown();thread.join()

    def test_fixed_storage_archive_index(self):
        import shutil
        first,volume=ordinary_archive(self.root/"first",b"fixed storage fixture")
        second=self.root/"second";shutil.copytree(first.parent,second)
        maps=Path(self.temp.name)/"maps";maps.mkdir()
        self.close_backend()
        self.process=subprocess.Popen([str(BINARY),"--usb-root",str(first.parent),"--ssd-root",str(second),"--map-root",str(maps)],
            stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True,bufsize=1)
        self.assertEqual(self.process.stdout.readline().strip(),"OK ready")
        catalogue=self.call("archive-library")
        generation=catalogue["generation"]
        entries=self.call("archive-library-page",generation=generation,start=0)["entries"]
        ids={e["location"]:e["ordinal"] for e in entries}
        self.call("archive-open",generation=generation,ordinal=ids["usb"])
        self.call("archive-profile",automatic=True,reconnect=True,dual_ram=True,learning=True,assistance=False,local_baseline=False)
        self.call("archive-candidate-local",generation=generation,ordinal=ids["ssd"])
        prepared=self.call("archive-prepare")
        status=self.call("archive-layout-status")
        self.assertEqual((status["storage"],status["reused"],status["local"]),("disk",False,1))
        self.assertEqual(prepared["mapped_files"],"1")
        # Local immutable index and the separate network registry namespace.
        expected=maps/(hashlib.sha256(first.read_bytes()).hexdigest()+".index")
        network_root=maps/"network-generations-v1"
        self.assertEqual(set(maps.iterdir()),{expected,network_root})
        self.assertTrue(network_root.is_dir())
        self.assertEqual(list((network_root/"indexes").iterdir()),[])
        self.assertEqual(expected.read_bytes(),first.read_bytes())
        self.assertEqual(self.call("archive-select",ordinal=0)["mode"],"geometry")
        self.call("archive-close")
        self.call("archive-open",generation=generation,ordinal=ids["ssd"])
        self.call("archive-prepare")
        self.assertTrue(self.call("archive-layout-status")["reused"])
        self.assertEqual(set(maps.iterdir()),{expected,network_root})
        self.assertEqual(expected.read_bytes(),first.read_bytes())
        self.assertEqual(list((network_root/"indexes").iterdir()),[])
        self.assertEqual(volume.read_bytes(),(second/volume.name).read_bytes())

    def test_persistent_inventory_pages(self):
        self.assertEqual(self.call("inventory-status"),{"state":"unsaved","count":0})
        self.assertEqual(self.call("inventory-save"),{"state":"saved","count":36})
        pages=[self.call("inventory-page",start=i,limit=16) for i in (0,16,32,36)]
        self.assertEqual([len(p["entries"]) for p in pages],[16,16,4,0])
        entries=[entry for page in pages for entry in page["entries"]]
        self.assertEqual(len({entry["path"] for entry in entries}),36)
        self.assertEqual({Path(entry["path"]).name for entry in entries if entry["bytes"] is not None},
            {f"file-{i:02}.txt" for i in range(35)})
        self.assertEqual(self.call("inventory-status"),{"state":"saved","count":36})
        self.assertEqual((self.root/"file-00.txt").read_bytes(),b"0")

    def test_manual_pause_survives_settings_replacement(self):
        self.call("maintenance",enabled=True)
        self.call("settings",workers=2,cache_mib=0)
        self.assertTrue(self.call("guard-status")["manual_pause"])
        self.assertTrue(self.call("guard-status")["maintenance_blocked"])
        self.call("maintenance",enabled=False)
        self.assertFalse(self.call("guard-status")["maintenance_blocked"])

    def test_controller_cache_and_observation_lifecycle(self):
        self.assertEqual(len(self.call("library")),24)
        initial=self.call("source-status")
        self.assertEqual(initial["state"],"no_read_observed")
        before=self.call("status")
        self.assertEqual(self.call("source-status"),initial)
        self.assertEqual(self.call("status"),before)
        self.assertEqual(self.call("read",id=0,offset=262136,length=20)["bytes"],20)
        after=self.call("status")
        source=self.call("source-status")
        self.assertEqual(source["successful_reads"],2)
        self.assertEqual(after["source_frame_reads"],2)
        self.assertEqual(after["learning_reads"],2)
        self.assertEqual(self.call("read",id=0,offset=262136,length=20)["bytes"],20)
        cached=self.call("status")
        self.assertEqual(cached["decoded_ram_hits"],2)
        self.assertEqual(self.call("source-status"),source)
        self.assertEqual(self.call("dataset-status",id=0)["verified_reads"],2)
        self.call("settings",workers=4,cache_mib=8)
        self.assertEqual(self.call("status"),cached)
        self.call("clear")
        cleared=self.call("status")
        self.assertEqual(cleared["ram_used_bytes"],0)
        self.assertEqual(cleared["learning_reads"],2)
        self.call("read",id=0,offset=262136,length=20)
        self.assertEqual(self.call("source-status")["successful_reads"],4)
        self.call("settings",workers=2,cache_mib=0)
        self.assertEqual(self.call("source-status")["successful_reads"],0)
        self.assertEqual(self.call("dataset-status",id=0)["verified_reads"],0)

if __name__=="__main__":
    unittest.main()
