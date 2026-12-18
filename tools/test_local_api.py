#!/usr/bin/env python3
"""Contract tests for the separate loopback generated-data development adapter."""
import unittest
import tempfile
from pathlib import Path
from local_ui import (translate, decode_response, parse_request, valid_host,
                      initialize_component_directories, COMPONENT_KINDS, archive_preparation_status, forge_preparation_status,
                      component_inspection_preferences, save_component_inspection_preference)

class Contract(unittest.TestCase):
    def test_legacy_archive_status_alias(self):
        self.assertIs(forge_preparation_status,archive_preparation_status)

    def test_archive_preparation_with_empty_or_missing_components(self):
        with tempfile.TemporaryDirectory() as work:
            root=Path(work)/"components"
            result=archive_preparation_status(root,"OK forge-data 1 4 1 8192")
            self.assertEqual(result["archive"],{"catalogue_prepared":True,"files":"4",
                "member_prepared":True,"member_bytes":"8192"})
            self.assertEqual(result["native_execution"],"unverified")
            self.assertEqual(result["activation"],"unavailable")
            self.assertEqual(len(result["categories"]),5)
            self.assertFalse(root.exists())
            initialize_component_directories(root)
            self.assertTrue(all(not c["versions"] for c in
                archive_preparation_status(root,"OK forge-data 1 4 1 8192")["categories"]))
            (root/"AMPR").rmdir()
            (root/"AMPR").write_bytes(b"keep")
            result=archive_preparation_status(root,"OK forge-data 1 4 1 8192")
            self.assertIn("inventory_error",result)
            self.assertTrue(result["archive"]["member_prepared"])
            self.assertEqual((root/"AMPR").read_bytes(),b"keep")

    def test_archive_preparation_rejects_inconsistent_observations(self):
        with tempfile.TemporaryDirectory() as work:
            root=Path(work)/"components"
            for row in ("OK forge-data 0 1 0 0","OK forge-data 1 1 0 1",
                        "OK forge-data 2 0 0 0","OK forge-data 1 -1 1 0",
                        "OK forge-data 1 18446744073709551616 0 0",
                        "OK forge-data 1 1 1 0 extra","ERR unavailable"):
                with self.assertRaises(ValueError):
                    archive_preparation_status(root,row)
            result=archive_preparation_status(root,"OK forge-data 0 0 0 0")
            self.assertFalse(result["archive"]["catalogue_prepared"])
            self.assertFalse(result["archive"]["member_prepared"])

    def test_component_inspection_preferences_persist_and_preserve_files(self):
        with tempfile.TemporaryDirectory() as work:
            root=Path(work)/"components"
            self.assertEqual(component_inspection_preferences(root),{})
            self.assertFalse(root.exists())
            initialize_component_directories(root)
            version=root/"AMPR"/"test-version"
            version.mkdir()
            marker=version/"existing.txt"
            marker.write_bytes(b"keep")
            self.assertEqual(save_component_inspection_preference(root,"AMPR","test-version"),
                {"AMPR":"test-version"})
            self.assertEqual(component_inspection_preferences(root),{"AMPR":"test-version"})
            self.assertEqual(archive_preparation_status(root,"OK forge-data 0 0 0 0")[
                "inspection_preferences"],{"AMPR":"test-version"})
            for bad in ("../bad","missing",""):
                if not bad:
                    continue
                with self.assertRaises(ValueError):
                    save_component_inspection_preference(root,"AMPR",bad)
            self.assertEqual(save_component_inspection_preference(root,"AMPR",""),{})
            self.assertEqual(marker.read_bytes(),b"keep")

    def test_component_inspection_preferences_refuse_shared_file(self):
        with tempfile.TemporaryDirectory() as work:
            root=Path(work)/"components"
            initialize_component_directories(root)
            outside=Path(work)/"keep"
            outside.write_bytes(b"{}")
            (root/".inspection-preferences.json").symlink_to(outside)
            with self.assertRaises(OSError):
                save_component_inspection_preference(root,"AMPR","")
            self.assertEqual(outside.read_bytes(),b"{}")

    def test_component_directory_initialization_is_empty_and_idempotent(self):
        with tempfile.TemporaryDirectory() as work:
            root=Path(work)/"private"/"components"
            catalog=initialize_component_directories(root)
            self.assertEqual(len(catalog["categories"]),5)
            self.assertEqual({p.name for p in root.iterdir()},set(COMPONENT_KINDS))
            for kind in COMPONENT_KINDS:
                self.assertEqual(list((root/kind).iterdir()),[])
            existing=root/"AMPR"/"custom"
            existing.mkdir()
            marker=existing/"existing.txt"
            marker.write_bytes(b"keep")
            initialize_component_directories(root)
            self.assertEqual(marker.read_bytes(),b"keep")

    def test_component_directory_conflict_is_not_removed(self):
        with tempfile.TemporaryDirectory() as work:
            root=Path(work)/"components"
            root.mkdir()
            conflict=root/"AMPR"
            conflict.write_bytes(b"keep")
            with self.assertRaises(ValueError):
                initialize_component_directories(root)
            self.assertEqual(conflict.read_bytes(),b"keep")
            self.assertEqual(list(root.iterdir()),[conflict])

    def test_optional_diagnostics_contract(self):
        self.assertEqual(translate({"action":"diagnostics-config","enabled":True}),"diagnostics-config 1")
        self.assertEqual(translate({"action":"diagnostics-report","index":7}),"diagnostics-report 7")
        self.assertEqual(decode_response("diagnostics-status","OK diagnostics off 0 0"),{"state":"off","allocated_bytes":0,"reports":0})
        with self.assertRaises(ValueError):decode_response("diagnostics-status","OK diagnostics off 128 1")
        with self.assertRaises(ValueError):translate({"action":"diagnostics-report","index":8})
        line="OK diagnostic-report "+"12"*32+" 1 0 "+"0 "*27+"0"
        self.assertEqual(decode_response("diagnostics-report",line)["generation"],"1")
        with self.assertRaises(ValueError):decode_response("diagnostics-report",line+" 99")
        self.assertEqual(decode_response("learning-blocks","OK learning-blocks 1 9 2 3"),{"blocks":[{"ordinal":9,"local":2,"lan":3}]})
        with self.assertRaises(ValueError):decode_response("learning-blocks","OK learning-blocks 1 9 2 2")

    def test_canonical_loopback_host_only(self):
        self.assertTrue(valid_host(["127.0.0.1:8765"],8765))
        self.assertTrue(valid_host(["127.0.0.1"],80))
        for values in [None, [], ["example.invalid:8765"], ["127.0.0.1"],
                       ["127.0.0.1:8764"], ["127.0.0.1:8765","example.invalid"],
                       ["localhost:8765"]]:
            self.assertFalse(valid_host(values,8765))

    def test_inventory_pages(self):
        self.assertEqual(translate({"action":"inventory-page","start":16,"limit":16}),"inventory-page 16 16")
        for start,limit in [(-1,16),(0,0),(0,17),(True,1)]:
            with self.assertRaises(ValueError):
                translate({"action":"inventory-page","start":start,"limit":limit})
        path="folder/ä file".encode().hex()
        self.assertEqual(decode_response("inventory-page",f"OK 0 2 2 -:{path} 9007199254740993:{path}"),
            {"start":0,"total":2,"entries":[{"path":"folder/ä file","bytes":None},{"path":"folder/ä file","bytes":"9007199254740993"}]})
        self.assertEqual(decode_response("inventory-page","OK 2 2 0"),{"start":2,"total":2,"entries":[]})
        for result in ["OK 3 2 0","OK 0 2 0","OK 0 1 2 -:61 -:62","OK 0 1 1","OK 0 1 1 -:00","OK 0 1 1 -:zz","OK 0 1 1 -1:61"]:
            with self.assertRaises(ValueError):
                decode_response("inventory-page",result)

    def test_archive_library_and_modes(self):
        self.assertEqual(translate({"action":"archive-library"}),"archive-library")
        self.assertEqual(translate({"action":"archive-library-page","generation":2,"start":16}),"archive-library-page 2 16")
        self.assertEqual(translate({"action":"archive-open","generation":2,"ordinal":0}),"archive-open 2 0")
        self.assertEqual(translate({"action":"archive-refresh","ordinal":3}),"archive-refresh 3")
        self.assertEqual(decode_response("archive-library","OK catalog 2 2 1"),
                         {"generation":2,"count":2,"configured":True})
        a="/data/ä game/ampr_zstd.index".encode().hex()
        b="/data/other/manifest".encode().hex()
        page=decode_response("archive-library-page",f"OK catalog-page 2 0 2 0:zstd:{a} 1:lz4:{b}")
        self.assertEqual([e["format"] for e in page["entries"]],["zstd","lz4"])
        self.assertEqual(page["entries"][0]["path"],"/data/ä game/ampr_zstd.index")
        self.assertEqual(decode_response("archive-open","OK zstd"),{"configured":True,"format":"zstd"})
        for mode in ("geometry","unavailable","single","dual","multi"):
            self.assertEqual(decode_response("archive-mode","OK mode "+mode+" none"),{"mode":mode,"refresh":"none"})
        self.assertEqual(decode_response("archive-refresh","OK mode dual reopened"),{"mode":"dual","refresh":"reopened"})
        for value in ["OK catalog-page 2 0 2",f"OK catalog-page 2 0 1 1:zstd:{a}",f"OK catalog-page 2 0 1 0:raw:{a}","OK catalog-page 2 0 1 0:zstd:00"]:
            with self.assertRaises(ValueError):
                decode_response("archive-library-page",value)
        for obj in [{"action":"archive-open","generation":0,"ordinal":0},{"action":"archive-open","generation":1,"ordinal":4097},{"action":"archive-mode","ordinal":True}]:
            with self.assertRaises(ValueError):
                translate(obj)

    def test_package_catalogue(self):
        self.assertEqual(translate({"action":"package-library","generation":2}),"package-library 2")
        self.assertEqual(translate({"action":"package-page","generation":2,"start":0}),"package-page 2 0")
        self.assertEqual(translate({"action":"package-status","generation":2,"ordinal":1}),"package-status 2 1")
        self.assertEqual(decode_response("package-library","OK packages 2 2"),{"generation":2,"count":2})
        a="/data/game.pkg".encode().hex()
        b="/data/other.fpkg".encode().hex()
        page=decode_response("package-page",f"OK packages-page 2 0 2 0:pkg:ps5:200:EP0000-PPSA12345_00-TEST:PPSA12345:{a} 1:fpkg:unknown:0:-:-:{b}")
        self.assertEqual(page["entries"][0]["title_id"],"PPSA12345")
        self.assertEqual(page["entries"][1]["format"],"fpkg")
        self.assertIsNone(page["entries"][1]["title_id"])
        self.assertEqual(decode_response("package-status","OK header-matched"),{"state":"header-matched","launch_available":False})
        self.assertEqual(decode_response("package-status","OK missing"),{"state":"missing","launch_available":False})
        with self.assertRaises(ValueError):
            decode_response("package-status","OK installed")
        with self.assertRaises(ValueError):
            translate({"action":"package-status","generation":0,"ordinal":0})
        with self.assertRaises(ValueError):
            decode_response("package-page",f"OK packages-page 2 0 1 0:pkg:ps5:1:-:INVALID:{a}")

    def test_title_metadata_and_folders(self):
        import json
        self.assertEqual(translate({"action":"folder-library","generation":2}),"folder-library 2")
        self.assertEqual(translate({"action":"folder-page","generation":2,"start":0}),"folder-page 2 0")
        self.assertEqual(translate({"action":"title-icon","kind":"folder","generation":2,"ordinal":0}),"title-icon folder 2 0")
        self.assertEqual(translate({"action":"archive-close"}),"archive-close")
        self.assertEqual(decode_response("archive-close","OK closed"),{"state":"closed"})
        metadata=json.dumps({"titleId":"PPSA12345","contentVersion":"01.001.000",
            "localizedParameters":{"defaultLanguage":"fi-FI","fi-FI":{"titleName":"Peli ä"},"en-US":{"titleName":"Game"}}}).encode().hex()
        path="/source/Peli".encode().hex()
        page=decode_response("folder-page",f"OK folders-page 2 0 1 0:folder:{path}:usb:{metadata}")
        item=page["entries"][0]
        self.assertEqual((item["title_id"],item["title_name"],item["version"],item["location"]),
            ("PPSA12345","Peli ä","01.001.000","usb"))
        malformed=decode_response("folder-page",f"OK folders-page 2 0 1 0:folder:{path}:ssd:7b")
        self.assertNotIn("title_id",malformed["entries"][0])
        self.assertEqual(decode_response("title-icon","OK absent"),{"image":None})
        with self.assertRaises(ValueError): decode_response("title-icon","OK 0000")
        with self.assertRaises(ValueError): translate({"action":"title-icon","kind":"folder","generation":2,"ordinal":0,"path":"/other"})
        with self.assertRaises(ValueError): decode_response("folder-page",f"OK folders-page 2 0 1 0:folder:{path}:remote:-")

    def test_network_manifest_and_settings(self):
        import json
        from local_ui import network_manifest, network_config
        cfg={"action":"network-config","enabled":True,"host":"192.168.1.5","port":18773,"root":"Games"}
        self.assertEqual(network_config(cfg)["host"],"192.168.1.5")
        self.assertEqual(network_config(cfg)["scan_depth"],5)
        self.assertEqual(network_config(cfg)["timeout_sec"],10)
        self.assertEqual(network_config(cfg)["workers"],4)
        self.assertEqual(network_config(cfg)["ram_mib"],128)
        self.assertEqual(network_config(cfg)["cache_limit_mib"],1024)
        self.assertIs(network_config(cfg)["prefetch"],True)
        self.assertIs(network_config(cfg)["debug"],False)
        self.assertIs(network_config({**cfg,"logging":True})["logging"],True)
        for field in ("debug","logging"):
            with self.assertRaises(ValueError):network_config({**cfg,field:1})
        self.assertIs(network_config({**cfg,"prefetch":False})["prefetch"],False)
        for field,values in (("ram_mib",(31,513,True)),("cache_limit_mib",(31,4097,True)),("prefetch",(0,1,"true"))):
            for value in values:
                with self.assertRaises(ValueError): network_config({**cfg,field:value})
        self.assertEqual(network_config({**cfg,"workers":8})["workers"],8)
        for workers in (0,9,True):
            with self.assertRaises(ValueError): network_config({**cfg,"workers":workers})
        self.assertIs(network_config(cfg)["reconnect"],True)
        self.assertEqual(network_config({**cfg,"timeout_sec":60,"reconnect":False})["timeout_sec"],60)
        self.assertIs(network_config({**cfg,"reconnect":False})["reconnect"],False)
        for timeout in (0,61,True):
            with self.assertRaises(ValueError): network_config({**cfg,"timeout_sec":timeout})
        with self.assertRaises(ValueError): network_config({**cfg,"reconnect":1})
        self.assertEqual(network_config({**cfg,"scan_depth":1})["scan_depth"],1)
        for depth in (0,11,True):
            with self.assertRaises(ValueError): network_config({**cfg,"scan_depth":depth})
        self.assertEqual(network_config({**cfg,"host":"Fileserver.local"})["host"],"fileserver.local")
        for host in ("8.8.8.8","::1","100.64.0.1","http://fileserver","bad name","999.1.1.1"):
            with self.assertRaises(ValueError): network_config({**cfg,"host":host})
        rows=[{"path":"Games/A/ampr_zstd.index","size":128},
              {"path":"Games/A/sce_sys/param.json","size":64},
              {"path":"Games/B/ampr_assets.index","size":8},
              {"path":"Other/C/ampr_zstd.index","size":128},
              {"path":"Other/C/sce_sys/param.json","size":64}]
        raw=json.dumps(rows).encode()
        self.assertEqual(network_manifest(raw,"Games"),[("Games/A/ampr_zstd.index","Games/A/sce_sys/param.json",128)])
        self.assertEqual(len(network_manifest(raw,"")),2)
        deep=json.dumps([{"path":"Games/A/B/ampr_zstd.index","size":128},{"path":"Games/A/B/sce_sys/param.json","size":32}]).encode()
        self.assertEqual(network_manifest(deep,"Games",1),[])
        self.assertEqual(len(network_manifest(deep,"Games",2)),1)
        folders=set()
        self.assertEqual(network_manifest(deep,"Games",1,folders),[])
        self.assertEqual(folders,{"Games/A"})
        folders=set()
        network_manifest(raw,"Games",1,folders)
        self.assertEqual(folders,{"Games/A"})
        with self.assertRaises(ValueError): network_manifest(json.dumps(rows+[rows[0]]).encode(),"")
        for path in ("../a","a//b","/absolute","a/../b","a:"+chr(92)+"b"):
            with self.assertRaises(ValueError):
                network_manifest(json.dumps([{"path":path,"size":1}]).encode(),"")

    def test_network_hostname_resolves_and_pins_catalogue_generation(self):
        import json
        import socket
        from unittest.mock import patch
        from local_ui import NetworkLibrary,resolve_network_endpoint
        def row(ip):return (socket.AF_INET,socket.SOCK_STREAM,socket.IPPROTO_TCP,"",(ip,18773))
        with patch("socket.getaddrinfo",return_value=[row("8.8.8.8")]):
            with self.assertRaises(ValueError):resolve_network_endpoint("fileserver.local",18773)
        network=NetworkLibrary(None)
        network.config.update(enabled=True,host="fileserver.local")
        calls=[]
        def request(command,cap):
            calls.append(command)
            if command.startswith("network-manifest "):
                return json.dumps([{"path":"A/ampr_zstd.index","size":128},{"path":"A/sce_sys/param.json","size":64}]).encode()
            return b"AMPRZPK1"
        network.request=request
        with patch("socket.getaddrinfo",return_value=[row("8.8.8.8"),row("192.168.1.5")]) as dns:
            result=network.handle({"action":"network-scan"})
            self.assertEqual(result["endpoint"],"192.168.1.5:18773")
            dns.return_value=[row("192.168.1.6")]
            network.file("A/ampr_zstd.index",8)
            self.assertEqual(dns.call_count,1)
            self.assertTrue(calls[-1].startswith("network-file 192.168.1.5:18773 "))
            result=network.handle({"action":"network-scan"})
            self.assertEqual(result["endpoint"],"192.168.1.6:18773")
            self.assertEqual(dns.call_count,2)

    def test_network_folder_pages_and_neutral_diagnostics(self):
        from local_ui import NetworkLibrary
        network=NetworkLibrary(None)
        network.generation=3
        network.state="connected"
        network.folders=["Games/"+str(i) for i in range(20)]
        page=network.handle({"action":"network-folders","generation":3,"start":16})
        self.assertEqual(page["folders"],network.folders[16:])
        self.assertEqual(page["total"],20)
        with self.assertRaises(ValueError):
            network.handle({"action":"network-folders","generation":2,"start":0})
        for _ in range(140):network.record("SCAN_OK")
        events=network.handle({"action":"network-diagnostics"})["events"]
        self.assertEqual(len(events),128)
        self.assertEqual(set(events[0]),{"event","generation","count"})
        network.clear("changed")
        self.assertEqual(network.folders,[])
        with self.assertRaises(ValueError):
            network.handle({"action":"network-folders","generation":3,"start":0})

    def test_network_persistent_log_is_opt_in_and_bounded(self):
        import json
        import tempfile
        from pathlib import Path
        from local_ui import NetworkLibrary
        with tempfile.TemporaryDirectory() as root:
            network=NetworkLibrary(None,root)
            path=Path(root)/"network-session.jsonl"
            network.record("SCAN_OK")
            self.assertFalse(path.exists())
            network.config["logging"]=True
            network.record("SCAN_OK")
            self.assertEqual(set(json.loads(path.read_text())),{"event","generation","count"})
            path.write_bytes(b"x"*(1024*1024))
            network.record("SCAN_OK")
            self.assertEqual(path.stat().st_size,1024*1024)
            self.assertEqual(network.log_state,"full")
            path.unlink()
            target=Path(root)/"unrelated"
            target.write_bytes(b"untouched")
            path.symlink_to(target)
            network.record("SCAN_OK")
            self.assertEqual(target.read_bytes(),b"untouched")
            self.assertEqual(network.log_state,"unavailable")

    def test_network_server_stats_are_neutral(self):
        import json
        from local_ui import NetworkLibrary
        network=NetworkLibrary(None)
        network.config.update(enabled=True,host="127.0.0.1")
        calls=[]
        def request(command,cap):
            calls.append(command)
            return json.dumps({"hits":42,"cache_bytes":123,"path":"private"}).encode()
        network.request=request
        result=network.handle({"action":"network-test"})
        self.assertEqual(calls,["network-stats 127.0.0.1:18773"])
        self.assertEqual(result["stats"],{"hits":"42","cache_bytes":"123"})
        self.assertEqual(network.events[-1]["event"],"TEST_OK")
        network.config["enabled"]=False
        with self.assertRaises(ValueError):network.handle({"action":"network-test"})

    def test_network_settings_file_roundtrip_and_safe_destination(self):
        import tempfile
        from pathlib import Path
        from unittest.mock import patch
        from local_ui import NetworkLibrary,read_network_settings,write_network_settings
        with tempfile.TemporaryDirectory() as root:
            root=Path(root)
            self.assertIsNone(read_network_settings(root))
            cfg={"action":"network-config","enabled":True,"host":"127.0.0.1","port":18773,"root":"Games","workers":2}
            with patch("local_ui.backend_line",return_value="OK network-policy"):
                network=NetworkLibrary(None,settings_root=root)
                self.assertEqual(network.handle(cfg)["settings_state"],"saved")
                restored=NetworkLibrary(None,settings_root=root)
                self.assertEqual(restored.config["workers"],2)
                self.assertEqual(restored.config["root"],"Games")
                self.assertEqual(restored.settings_state,"saved")
            path=root/"network-settings.v1.json"
            path.unlink()
            target=root/"unrelated"
            target.write_bytes(b"keep")
            path.symlink_to(target)
            with self.assertRaises((ValueError,OSError)):read_network_settings(root)
            with self.assertRaises(ValueError):write_network_settings(root,restored.config)
            self.assertEqual(target.read_bytes(),b"keep")

    def test_network_changed_metadata_requires_new_generation(self):
        import json
        from local_ui import NetworkLibrary
        network=NetworkLibrary(None)
        network.config={"enabled":True,"host":"127.0.0.1","port":18773,"root":"Games"}
        network.generation=3
        network.state="connected"
        network.entries=[("Games/A/ampr_zstd.index","Games/A/sce_sys/param.json",128)]
        title={"titleId":"PPSA12345","titleName":"Before"}
        network.file=lambda path,limit: b"AMPRZPK1" if limit==8 else json.dumps(title).encode()
        network.handle({"action":"network-page","generation":3,"start":0})
        title["titleName"]="After"
        for action in ("network-inspect","network-inspect","network-open"):
            with self.assertRaises(ValueError):
                network.handle({"action":action,"generation":3,"ordinal":0})
        self.assertEqual(network.state,"changed")
        self.assertEqual(network.generation,4)

    def test_backend_deadline_rejects_partial_response_and_stops_child(self):
        import subprocess
        import sys
        from local_ui import backend_line
        with subprocess.Popen([sys.executable,"-u","-c",
            "import sys,time; sys.stdin.readline(); sys.stdout.write('OK partial'); sys.stdout.flush(); time.sleep(60)"],
            stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True) as backend:
            with self.assertRaisesRegex(ValueError,"deadline exceeded"):
                backend_line(backend,"status",timeout=0.2)
            self.assertIsNotNone(backend.poll())
            with self.assertRaisesRegex(ValueError,"unavailable"):
                backend_line(backend,"status",timeout=0.2)

    def test_loose_member_contract(self):
        value=decode_response("archive-select","OK selected 0 3 0 0 0 0 1 loose 0 0 0 0 1")
        self.assertEqual(value["mode"],"loose")
        self.assertEqual(value["packed"],"0")
        with self.assertRaises(ValueError):
            decode_response("archive-select","OK selected 0 3 1 1 1 3 1 loose 0 0 0 0 1")
        self.assertEqual(decode_response("archive-mode","OK mode loose none")["mode"],"loose")

    def test_scan_and_cancel_contract(self):
        self.assertEqual(translate({"action":"scan-depth","depth":5}),"scan-depth 5")
        self.assertEqual(translate({"action":"scan-report"}),"scan-report")
        self.assertEqual(decode_response("scan-depth","OK depth 3"),{"depth":3})
        self.assertEqual(decode_response("scan-report","OK scan 3 12 1 8 100"),
                         {"state":"scanned","depth":3,"visited":12,"skipped_links":1,"files":8,"logical_bytes":"100"})
        self.assertEqual(decode_response("cancel-queued","OK cancelled 2 3"),{"candidates":2,"advice":3})
        with self.assertRaises(ValueError):translate({"action":"scan-depth","depth":6})
        with self.assertRaises(ValueError):decode_response("scan-report","OK scan 3 12 13 8 100")

    def test_application_runtime_status(self):
        self.assertEqual(translate({"action":"application-status"}),"application-status")
        self.assertEqual(decode_response("application-status","OK application prepared 2 unavailable"),
                         {"preview":"prepared","generation":"2","native":"unavailable"})
        self.assertEqual(decode_response("application-status","OK application closed 0 unavailable")["preview"],"closed")
        with self.assertRaises(ValueError):decode_response("application-status","OK application prepared 0 unavailable")
        with self.assertRaises(ValueError):decode_response("application-status","OK application mounted 1 available")
        with self.assertRaises(ValueError):translate({"action":"application-status","app":"sample.app"})

    def test_portable_home_status(self):
        self.assertEqual(translate({"action":"home-status"}),"home-status")
        self.assertEqual(decode_response("home-status","OK home unavailable none 0"),
                         {"state":"unavailable","ownership":"none","generation":0})
        with self.assertRaises(ValueError):decode_response("home-status","OK home registered owned 1")

    def test_verified_primary_switch_api(self):
        self.assertEqual(translate({"action":"archive-switch-local","generation":2,"ordinal":1}),"archive-switch-local 2 1")
        self.assertEqual(translate({"action":"archive-switch-status"}),"archive-switch-status")
        self.assertEqual(decode_response("archive-switch-status","OK switch-status verified 0 3"),
                         {"verified":True,"blocked":False,"ordinal":3})
        self.assertEqual(decode_response("archive-switch-status","OK switch-status unprepared 1 -"),
                         {"verified":False,"blocked":True,"ordinal":None})
        self.assertEqual(decode_response("archive-switch-local","OK zstd"),{"configured":True,"format":"zstd"})
        with self.assertRaises(ValueError):decode_response("archive-switch-status","OK switch-status verified 0 -")
        with self.assertRaises(ValueError):translate({"action":"archive-switch-local","generation":0,"ordinal":1})

    def test_idle_replica_refresh(self):
        self.assertEqual(translate({"action":"archive-idle-refresh","ordinal":2}),"archive-idle-refresh 2")
        self.assertEqual(decode_response("archive-idle-refresh","OK mode single paused"),
                         {"mode":"single","refresh":"paused"})

    def test_guard_status_and_manual_pause(self):
        self.assertEqual(translate({"action":"guard-status"}),"guard-status")
        self.assertEqual(translate({"action":"maintenance","enabled":True}),"maintenance 1")
        with self.assertRaises(ValueError):translate({"action":"maintenance","enabled":1})
        self.assertEqual(decode_response("guard-status","OK guard 1 0 0 1 unavailable"),
                         {"manual_pause":True,"foreground_busy":False,"pressure":False,"maintenance_blocked":True,"native":"unavailable"})
        with self.assertRaises(ValueError):decode_response("guard-status","OK guard 1 0 0 0 unavailable")

    def test_archive_engine_profiles_and_assistance(self):
        profile={"action":"archive-profile","automatic":True,"reconnect":True,"dual_ram":False,
                 "learning":True,"assistance":True,"local_baseline":True}
        self.assertEqual(translate(profile),"archive-profile 1 1 0 1 1 1")
        with self.assertRaises(ValueError): translate({**profile,"dual_ram":1})
        self.assertEqual(translate({"action":"archive-candidate-local","generation":2,"ordinal":1}),"archive-candidate-local 2 1")
        self.assertEqual(translate({"action":"archive-assist","ordinal":0,"offset":0,"length":8}),"archive-assist 0 0 8")
        self.assertEqual(decode_response("archive-assist","OK assist 1 2 3"),{"written":1,"existing":2,"denied":3})
        info=decode_response("archive-copies","OK copies 1 0:0:1:0:2:128:0:1000 0:1:0:1:0:0:1:0")
        self.assertEqual(info["pending"],1)
        self.assertEqual(info["copies"][0]["bytes_per_second"],"1000")
        self.assertFalse(info["copies"][1]["available"])
        self.assertTrue(info["copies"][1]["network"])

    def test_fixed_storage_layout_status(self):
        self.assertEqual(translate({"action":"archive-layout-status"}),"archive-layout-status")
        self.assertEqual(decode_response("archive-layout-status","OK layout disk 1 512 1 1 0"),
            {"storage":"disk","reused":True,"bytes":"512","local":1,"network":1,"rejected":0})
        with self.assertRaises(ValueError):
            decode_response("archive-layout-status","OK layout disk 1 512 1 1 31")

    def test_sparse_mirror_status(self):
        self.assertEqual(translate({'action':'archive-mirror-status'}),'archive-mirror-status')
        self.assertEqual(decode_response('archive-mirror-status','OK mirror 1 32 2'),{'available':True,'used_bytes':'32','records':2})
        with self.assertRaises(ValueError): decode_response('archive-mirror-status','OK mirror 0 32 2')

    def test_title_playgo_preference(self):
        title="PPSA12345"
        self.assertEqual(translate({"action":"title-playgo-get","title_id":title}),"title-playgo-get PPSA12345")
        self.assertEqual(translate({"action":"title-playgo-set","title_id":title,"enabled":False}),"title-playgo-set PPSA12345 0")
        self.assertEqual(decode_response("title-playgo-get","OK playgo 1 stored"),{"enabled":True,"storage_available":True,"applied":False})
        self.assertEqual(decode_response("title-playgo-set","OK playgo 0 stored"),{"enabled":False,"storage_available":True,"applied":False})
        with self.assertRaises(ValueError):translate({"action":"title-playgo-set","title_id":title,"enabled":1})
        with self.assertRaises(ValueError):translate({"action":"title-playgo-get","title_id":"../bad"})
        with self.assertRaises(ValueError):decode_response("title-playgo-set","OK playgo 0 unavailable")
        with self.assertRaises(ValueError):decode_response("title-playgo-get","OK playgo 1 applied")

    def test_system_title_profiles(self):
        flags=dict(automatic=True,reconnect=True,dual_ram=False,learning=True,assistance=False,local_baseline=False,server_assistance=False)
        self.assertEqual(translate({"action":"title-profile-get","title_id":"PPSA12345"}),"title-profile-get PPSA12345")
        self.assertEqual(translate({"action":"title-profile-set","title_id":"PPSA12345",**flags}),"title-profile-set PPSA12345 1101000")
        self.assertEqual(decode_response("title-profile-get","OK saved 1101000"),{"state":"saved","profile":flags})
        self.assertEqual(decode_response("title-profile-set","OK saved"),{"state":"saved"})
        self.assertEqual(decode_response("title-profile-get","OK missing"),{"state":"missing"})
        with self.assertRaises(ValueError):translate({"action":"title-profile-get","title_id":"../bad"})
        self.assertEqual(decode_response("archive-bitmap-status","OK bitmap 500000"),{"bytes":500000})
        self.assertEqual(decode_response("archive-compact-state","OK compacted 1"),{"changed":True})

    def test_title_source_status(self):
        self.assertEqual(translate({"action":"archive-title-sources"}),"archive-title-sources")
        self.assertEqual(decode_response("archive-title-sources","OK title-sources partial 2 1 1 0 0"),
                         {"mode":"partial","referenced":2,"verified":1,"available":1,"pending":0,"missing_copies":0})
        self.assertEqual(decode_response("archive-title-sources","OK title-sources dual 2 2 2 0 0")["mode"],"dual")
        with self.assertRaises(ValueError):decode_response("archive-title-sources","OK title-sources dual 2 1 1 0 0")

    def test_rebuild_all_title_states(self):
        self.assertEqual(translate({"action":"archive-rebuild-all-state"}),"archive-rebuild-all-state")
        self.assertEqual(decode_response("archive-rebuild-all-state","OK rebuilt-all 2"),{"titles":2})
        with self.assertRaises(ValueError):decode_response("archive-rebuild-all-state","OK rebuilt-all -1")

    def test_title_cache_state(self):
        for action in ("archive-title-cache-status","archive-rebuild-state","archive-reclaim-state"):
            self.assertEqual(translate({"action":action}),action)
        self.assertEqual(decode_response("archive-title-cache-status","OK title-cache 1 32 2"),
                         {"available":True,"blocks":32,"present":2})
        self.assertEqual(decode_response("archive-rebuild-state","OK rebuilt"),{"state":"rebuilt"})
        self.assertEqual(decode_response("archive-reclaim-state","OK reclaimed 42"),{"released_bytes":"42"})
        with self.assertRaises(ValueError):decode_response("archive-reclaim-state","OK reclaimed -1")
        with self.assertRaises(ValueError): decode_response("archive-title-cache-status","OK title-cache 1 32 33")

    def test_server_assistance_api(self):
        self.assertEqual(translate({"action":"archive-advice-config","enabled":True}),"archive-advice-config 1")
        self.assertEqual(translate({"action":"archive-advice-step","ordinal":4}),"archive-advice-step 4")
        self.assertEqual(decode_response("archive-advice-config","OK advice 1"),{"enabled":True})
        self.assertEqual(decode_response("archive-advice-step","OK advice-step written 2"),{"state":"written","pending":2})
        with self.assertRaises(ValueError): translate({"action":"archive-advice-config","enabled":1})
        with self.assertRaises(ValueError): decode_response("archive-advice-step","OK advice-step idle 17")

    def test_exact_actions(self):
        self.assertEqual(translate({"action":"status"}),"status")
        self.assertEqual(translate({"action":"source-status"}),"source-status")
        self.assertEqual(translate({"action":"geometry-status"}),"geometry-status")
        self.assertEqual(translate({"action":"dataset-status","id":23}),"dataset-status 23")
        self.assertEqual(translate({"action":"library"}),"list")
        self.assertEqual(translate({"action":"clear"}),"clear")
        self.assertEqual(translate({"action":"read","id":0,"offset":0,"length":1048576}),"read 0 0 1048576")
        self.assertEqual(translate({"action":"settings","workers":4,"cache_mib":8}),"settings 4 8")
        self.assertEqual(translate({"action":"pressure","enabled":False}),"pressure off")

    def test_reject_invalid_requests(self):
        for req in [
            None, [], {"action":"status","extra":1},
            {"action":"source-status","id":"other"},
            {"action":"geometry-status","path":"external"},
            {"action":"dataset-status","id":24}, {"action":"dataset-status","id":True},
            {"action":"dataset-status","id":0,"path":"external"},
            {"action":"read","id":True,"offset":0,"length":1},
            {"action":"read","id":24,"offset":0,"length":1},
            {"action":"read","id":0,"offset":-1,"length":1},
            {"action":"read","id":0,"offset":0,"length":1048577},
            {"action":"settings","workers":0,"cache_mib":8},
            {"action":"settings","workers":4,"cache_mib":3},
            {"action":"pressure","enabled":1},
            {"action":"unknown"},
        ]:
            with self.subTest(req=req), self.assertRaises((ValueError,TypeError)):
                translate(req)

    def test_duplicate_json_fields(self):
        for data in [b'{"action":"status","action":"clear"}',
                     b'{"action":"read","id":0,"id":1,"offset":0,"length":1}']:
            with self.assertRaises(ValueError):
                parse_request(data)
        self.assertEqual(parse_request(b'{"action":"status"}'),{"action":"status"})

    def test_source_status(self):
        empty=decode_response("source-status","OK 100 0 0 0 0 0 0 0 0 0 0 0")
        self.assertIsNone(empty["last_read_us"])
        self.assertEqual(empty["state"],"no_read_observed")
        read=decode_response("source-status","OK 100 1 0 0 20 10 1 10 0 0 0 0")
        self.assertEqual(read["state"],"last_read_succeeded")
        self.assertEqual(read["physical_bytes"],20)
        failed=decode_response("source-status","OK 100 1 1 1 20 15 1 5 0 0 0 0")
        self.assertEqual(failed["state"],"failure_recorded")
        for value in ["OK 0 0 0 0 0 0 0 0 0 0 0 0",
                      "OK 100 1 0 1 20 10 1 10 0 0 0 0",
                      "OK 100 1 0 0 20 10 0 10 0 0 0 0",
                      "OK 100 1 0 0 20 10 1 11 0 0 0 0",
                      "OK 100 0 0 0 0 0 0 0 1 1 1 0"]:
            with self.assertRaises(ValueError):
                decode_response("source-status",value)

    def test_geometry_status(self):
        r=decode_response("geometry-status","OK 2 4 100 90 80 10 20 2 1")
        self.assertEqual(r["covered_bytes"],80)
        self.assertEqual(r["duplicate_extents"],1)
        for value in ["OK 0 4 100 90 80 10 20 2 1",
                      "OK 2 4 100 90 80 10 10 2 1",
                      "OK 2 4 100 90 80 9 20 2 1",
                      "OK 2 4 100 90 80 10 20 2 5",
                      "OK 2 4 100 90 80 10 20 2",
                      "OK 2 4 9007199254740992 90 80 10 20 2 1"]:
            with self.assertRaises(ValueError):
                decode_response("geometry-status",value)

    def test_dataset_status(self):
        self.assertEqual(decode_response("dataset-status","OK 2 1 50 120"),
            {"verified_reads":2,"rejected_reads":1,"delivered_bytes":50,"last_read_us":120})
        for result in ["OK 0 0 0 0","OK 1 0 0 0"]:
            self.assertEqual(decode_response("dataset-status",result)["delivered_bytes"],0)
        for result in ["OK 0 0 1 0","OK 0 0 0 1","OK 1 0 1048577 0","OK 1 -1 0 0","OK 1 2 3"]:
            with self.assertRaises(ValueError):
                decode_response("dataset-status",result)

    def test_backend_results(self):
        self.assertEqual(decode_response("library","OK "),[])
        items=decode_response("library","OK 0:1024:dataset/sample.bin")
        self.assertEqual(items[0]["size"],1024)
        self.assertEqual(items[0]["source"],"local_fixture")
        s=decode_response("status","OK 4 2 0 2048 3 2 50 1 4 24 0 0 8192 2 1 100 0 0 0 2 3 2 3 1 2 1024 30000")
        self.assertTrue(s["pressure"])
        self.assertFalse(s["library_truncated"])
        self.assertEqual(s["configured_ram_bytes"],8192)
        self.assertEqual(s["verified_reads"],2)
        self.assertEqual(s["rejected_reads"],1)
        self.assertEqual(s["last_read_us"],100)
        self.assertEqual(s["decoded_ram_hits"],2)
        self.assertEqual(s["learning_reads"],3)
        self.assertEqual(s["learning_limit"],1024)
        self.assertEqual(decode_response("read","OK 50 0.1")["bytes"],50)
        self.assertEqual(decode_response("clear","OK cleared"),{"applied":True})
        for action,response in [
            ("status","OK 4 2 0 2048 3 2 50 0 4 24 0 0 8192 2 1 100 1 0 0 2 3 2 3 1 2 1024 30000"),
            ("status","OK 4 2 0 2048 3 2 50 0 4 24 0 0 8192 2 1 100 0 0 0 2 3 2 4 1 2 1024 30000"),
            ("read","ERR invalid_or_mismatch"),("status","OK 1 2"),("library",""),
            ("read","OK 1 nan"),("read","OK -1 0"),("clear","OK unrelated"),
            ("library","OK 0:1024:a 0:1024:b"),
            ("library","OK 24:1024:a"),
            ("library","OK 1:-1:a"),
            ("library","OK 1:1024:"),
            ("status","OK 1 2 0 2048 3 2 50 0 4 24 0 0 8192 2 1 100 0 0 0 2 3 2 3 1 2 1024 30000"),
            ("status","OK 4 2 4096 2048 3 2 50 0 4 24 0 0 8192 2 1 100 0 4096 0 2 3 2 3 1 2 1024 30000"),
            ("status","OK 4 2 0 2048 3 2 50 2 4 24 0 0 8192 2 1 100 0 0 0 2 3 2 3 1 2 1024 30000"),
        ]:
            with self.assertRaises(ValueError):
                decode_response(action,response)

if __name__=="__main__":
    unittest.main()
