#!/usr/bin/env python3
"""Loopback-only RC8 visual shell with a typed generated-data host API."""
import argparse
import base64
import json
import ipaddress
import math
import os
import stat
import tempfile
from pathlib import Path
import secrets
import subprocess
import queue
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

ROOT = Path(__file__).resolve().parents[1]
PRODUCT_VERSION = (ROOT / "VERSION").read_text(encoding="utf-8").strip()
TOKEN = secrets.token_hex(24)
REFERENCE = ROOT.parent/"rc6/vendor/kraken-runtime/src/ui.html"

# Per-command host watchdog. Full archive validation is intentionally given
# a much larger budget than ordinary reads or status polls.
BACKEND_TIMEOUT = 120
LONG_BACKEND_TIMEOUT = 3600
LONG_ACTIONS = {"archive-prepare","archive-select","archive-audit","compare-member","archive-switch-local",
                "copy-verify","inventory-save","archive-library","archive-rebuild-all-state",
                "archive-reclaim-state","archive-compact-state"}

def stop_backend(backend):
    if backend.poll() is None:
        backend.kill()
    try:
        backend.wait(timeout=5)
    except subprocess.TimeoutExpired:
        pass

def backend_line(backend,command=None,cap=8192,timeout=BACKEND_TIMEOUT):
    """One serialized exchange, bounded even for partial pipe output.
    On a broken frame or deadline, stop the child rather than risk interpreting
    a delayed response as the next command's response. The UI must restart.
    """
    if backend.poll() is not None:
        raise ValueError("Rust backend unavailable; restart host UI")
    result=queue.Queue(maxsize=1)
    def exchange():
        try:
            if command is not None:
                backend.stdin.write(command+"\n")
                backend.stdin.flush()
            result.put((True,backend.stdout.readline(cap)))
        except (OSError,ValueError) as exc:
            result.put((False,exc))
    worker=threading.Thread(target=exchange,daemon=True)
    worker.start()
    try:
        ok,value=result.get(timeout=timeout)
    except queue.Empty:
        stop_backend(backend)
        raise ValueError("Rust backend deadline exceeded; restart host UI") from None
    if not ok or not value.endswith("\n"):
        stop_backend(backend)
        raise ValueError("incomplete backend response; restart host UI")
    return value

def shell():
    # Keep the original static document and its styles/artwork, not its
    # platform-specific runtime scripts. Fail closed if its structure changes.
    source = REFERENCE.read_text(encoding="utf-8")
    if source.count("<script>") != 1 or source.lower().count("<script") != 1:
        raise ValueError("unexpected RC8 document structure")
    static = source.split("<script>",1)[0]
    static = static.replace("__MONKEY_VERSION__", PRODUCT_VERSION + " / Engine Host Lab")
    static = static.replace("__MONKEY_BUILD_ID__", "development / host lab")
    static = static.replace("Kraken foundation: __VERSION__", "Monkey Engine: " + PRODUCT_VERSION + " · RC8 historical reference")
    static = static.replace("· SourceGuard · Kraken 0.3.1", "· SourceGuard · Monkey Engine")
    return static.replace("</head>", f'<meta name="host-session" content="{TOKEN}"></head>',1) + '<script src="/rc8-host-ui.js"></script></body></html>'

def integer(value,lo,hi):
    if type(value) is not int or not lo<=value<=hi:
        raise ValueError("integer outside allowed range")
    return value

def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON field")
        result[key] = value
    return result

def parse_request(data):
    return json.loads(data, object_pairs_hook=unique_object)

def title_fields(encoded):
    """Parse only bounded display metadata; never interpret paths or commands."""
    if encoded=="-":
        return {}
    if not 1<=len(encoded)<=131072:
        raise ValueError("invalid title metadata length")
    try:
        value=json.loads(bytes.fromhex(encoded).decode("utf-8-sig"),object_pairs_hook=unique_object)
    except (ValueError,RecursionError):
        return {}
    if not isinstance(value,dict):
        return {}
    def clean(s,limit):
        if not isinstance(s,str):
            return None
        s=s.strip()
        return s if 0<len(s)<=limit and not any(ord(ch)<32 or 127<=ord(ch)<=159 or 0xD800<=ord(ch)<=0xDFFF for ch in s) else None
    tid=clean(value.get("titleId") or value.get("title_id"),9)
    if tid and (len(tid)!=9 or tid[:4] not in ("PPSA","CUSA") or not tid[4:].isascii() or not tid[4:].isdigit()):
        tid=None
    lp=value.get("localizedParameters")
    lp=lp if isinstance(lp,dict) else {}
    def localized(lang):
        item=lp.get(lang)
        return clean(item.get("titleName"),512) if isinstance(item,dict) else None
    default=lp.get("defaultLanguage")
    title=(localized(default) if isinstance(default,str) else None) or localized("en-US")
    if not title:
        title=next((name for lang in lp if (name:=localized(lang))),None)
    title=title or clean(value.get("titleName"),512)
    version=clean(value.get("contentVersion"),64)
    return {"title_id":tid,"title_name":title,"version":version}

def translate(obj):
    if not isinstance(obj,dict):
        raise ValueError("expected JSON object")
    action=obj.get("action")
    if action in ("library","status","clear","source-status","geometry-status","snapshot","archive-status","settings-mode","cache-status","compare-status","compare-member","archive-info") and set(obj)=={"action"}:
        return {"library":"list","status":"status","clear":"clear","source-status":"source-status","geometry-status":"geometry-status","snapshot":"snapshot","archive-status":"archive-status","settings-mode":"settings-mode","cache-status":"cache-status","compare-status":"compare-status","compare-member":"compare-member","archive-info":"archive-info"}[action]
    if action in ("guard-status","archive-switch-status","home-status","application-status","scan-report","cancel-queued","scan-depth","diagnostics-status","diagnostics-reset","learning-blocks") and set(obj)=={"action"}:
        return action
    if action=="diagnostics-config" and set(obj)=={"action","enabled"} and type(obj["enabled"]) is bool:
        return "diagnostics-config "+("1" if obj["enabled"] else "0")
    if action=="diagnostics-report" and set(obj)=={"action","index"}:
        return "diagnostics-report "+str(integer(obj["index"],0,7))
    if action=="scan-depth" and set(obj)=={"action","depth"}:
        return "scan-depth "+str(integer(obj["depth"],1,5))
    if action=="maintenance" and set(obj)=={"action","enabled"} and type(obj["enabled"]) is bool:
        return "maintenance "+("1" if obj["enabled"] else "0")
    if action in ("inventory-status","inventory-save") and set(obj)=={"action"}:
        return action
    if action=="inventory-page" and set(obj)=={"action","start","limit"}:
        return "inventory-page %d %d"%(integer(obj["start"],0,1000000),integer(obj["limit"],1,16))
    if action=="inventory-entry" and set(obj)=={"action","ordinal"}:
        return action+" "+str(integer(obj["ordinal"],0,1000000))
    if action in ("title-playgo-get","title-playgo-set"):
        import re
        expected={"action","title_id"} if action=="title-playgo-get" else {"action","title_id","enabled"}
        if set(obj)!=expected or not isinstance(obj["title_id"],str) or not re.fullmatch(r"(PPSA|CUSA)[0-9]{5}",obj["title_id"]):
            raise ValueError("invalid PlayGo preference")
        if action=="title-playgo-set":
            if type(obj["enabled"]) is not bool:raise ValueError("invalid PlayGo preference flag")
            return action+" "+obj["title_id"]+" "+("1" if obj["enabled"] else "0")
        return action+" "+obj["title_id"]
    if action in ("title-profile-get","title-profile-set"):
        import re
        keys=("automatic","reconnect","dual_ram","learning","assistance","local_baseline","server_assistance")
        expected={"action","title_id"} if action=="title-profile-get" else {"action","title_id",*keys}
        if set(obj)!=expected or not isinstance(obj["title_id"],str) or not re.fullmatch(r"(PPSA|CUSA)[0-9]{5}",obj["title_id"]):
            raise ValueError("invalid title profile")
        command=action+" "+obj["title_id"]
        if action=="title-profile-set":
            if any(type(obj[k]) is not bool for k in keys):
                raise ValueError("invalid title profile flags")
            command+=" "+"".join("1" if obj[k] else "0" for k in keys)
        return command
    if action in ("archive-mirror-status","archive-title-cache-status","archive-rebuild-state","archive-bitmap-status","archive-compact-state","archive-reclaim-state","archive-rebuild-all-state") and set(obj)=={"action"}:
        return action
    if action=="archive-advice-config" and set(obj)=={"action","enabled"}:
        if type(obj["enabled"]) is not bool:
            raise ValueError("invalid server assistance flag")
        return "archive-advice-config "+("1" if obj["enabled"] else "0")
    if action in ("archive-advice-step","archive-prefetch-step") and set(obj)=={"action","ordinal"}:
        return action+" "+str(integer(obj["ordinal"],0,2**32-1))
    if action=="archive-profile":
        keys=("automatic","reconnect","dual_ram","learning","assistance","local_baseline")
        if set(obj)!={"action",*keys} or any(type(obj[k]) is not bool for k in keys):
            raise ValueError("invalid archive profile")
        return "archive-profile "+" ".join("1" if obj[k] else "0" for k in keys)
    if action=="archive-candidate-local" and set(obj)=={"action","generation","ordinal"}:
        return "archive-candidate-local %d %d"%(integer(obj["generation"],1,2**53-1),integer(obj["ordinal"],0,4096))
    if action=="archive-copies" and set(obj)=={"action","ordinal"}:
        return "archive-copies "+str(integer(obj["ordinal"],0,2**32-1))
    if action=="archive-assist" and set(obj)=={"action","ordinal","offset","length"}:
        return "archive-assist %d %d %d"%(integer(obj["ordinal"],0,2**32-1),integer(obj["offset"],0,2**53-1),integer(obj["length"],1,1048576))
    if action=="archive-close" and set(obj)=={"action"}:
        return action
    if action=="title-icon" and set(obj)=={"action","kind","generation","ordinal"}:
        if obj["kind"] not in ("archive","folder"):
            raise ValueError("invalid title source")
        return "title-icon %s %d %d"%(obj["kind"],integer(obj["generation"],1,2**53-1),integer(obj["ordinal"],0,4096))
    if action in ("package-library","folder-library") and set(obj)=={"action","generation"}:
        return action+" "+str(integer(obj["generation"],1,2**53-1))
    if action=="folder-page" and set(obj)=={"action","generation","start"}:
        return "folder-page %d %d"%(integer(obj["generation"],1,2**53-1),integer(obj["start"],0,4096))
    if action=="folder-status" and set(obj)=={"action","generation","ordinal"}:
        return "folder-status %d %d"%(integer(obj["generation"],1,2**53-1),integer(obj["ordinal"],0,4096))
    if action in ("package-page","package-status"):
        key="start" if action=="package-page" else "ordinal"
        if set(obj)=={"action","generation",key}:
            return "%s %d %d"%(action,integer(obj["generation"],1,2**53-1),integer(obj[key],0,4096))
    if action=="archive-library" and set(obj)=={"action"}:
        return action
    if action in ("archive-library-page","archive-open","archive-switch-local"):
        key="start" if action=="archive-library-page" else "ordinal"
        if set(obj)=={"action","generation",key}:
            return "%s %d %d"%(action,integer(obj["generation"],1,2**53-1),integer(obj[key],0,4096))
    if action in ("archive-mode","archive-refresh","archive-idle-refresh") and set(obj)=={"action","ordinal"}:
        return action+" "+str(integer(obj["ordinal"],0,2**32-1))
    if action in ("archive-prepare","archive-layout-status","archive-title-sources") and set(obj)=={"action"}:
        return action
    if action in ("archive-page","archive-select") and set(obj)=={"action","ordinal"}:
        return action+" "+str(integer(obj["ordinal"],0,2**32-1))
    if action=="archive-read" and set(obj)=={"action","ordinal","offset","length"}:
        return "archive-read %d %d %d"%(integer(obj["ordinal"],0,2**32-1),
            integer(obj["offset"],0,2**53-1),integer(obj["length"],1,1048576))
    if action in ("copy-info","copy-status","copy-verify") and set(obj)=={"action"}:
        return action
    if action=="archive-audit" and set(obj)=={"action","mode"}:
        if obj["mode"] not in ("structure","decode"):
            raise ValueError("invalid archive audit mode")
        return "archive-audit "+obj["mode"]
    if action=="cache-store" and set(obj)=={"action","id"}:
        return "cache-store %d"%integer(obj["id"],0,23)
    if action=="dataset-status" and set(obj)=={"action","id"}:
        return "dataset-status %d"%integer(obj["id"],0,23)
    if action=="read" and set(obj)=={"action","id","offset","length"}:
        return "read %d %d %d"%(integer(obj["id"],0,23),integer(obj["offset"],0,2**32-1),integer(obj["length"],0,1048576))
    if action=="settings" and set(obj)=={"action","workers","cache_mib"}:
        workers=integer(obj["workers"],1,4)
        cache=integer(obj["cache_mib"],0,64)
        if cache not in (0,2,4,8,16,32,64):
            raise ValueError("unsupported RAM capacity")
        return f"settings {workers} {cache}"
    if action=="pressure" and set(obj)=={"action","enabled"} and type(obj["enabled"]) is bool:
        return "pressure "+("on" if obj["enabled"] else "off")
    raise ValueError("unsupported host action")

def decode_response(action,line):
    if not line.startswith("OK "):
        raise ValueError(line or "backend stopped")
    value=line[3:]
    if action=="diagnostics-status":
        fields=value.split()
        if len(fields)!=4 or fields[0]!="diagnostics" or fields[1] not in ("off","unavailable","loaded"):
            raise ValueError("invalid diagnostics status")
        bytes_,count=integer(int(fields[2]),0,65536),integer(int(fields[3]),0,8)
        if (fields[1]=="loaded")!=(bytes_>0) or (fields[1]!="loaded" and count!=0):
            raise ValueError("invalid diagnostics allocation")
        return {"state":fields[1],"allocated_bytes":bytes_,"reports":count}
    if action=="diagnostics-config":
        if value not in ("diagnostics on","diagnostics off"):raise ValueError("invalid module configuration")
        return {"enabled":value.endswith(" on")}
    if action=="diagnostics-reset":
        if value!="diagnostics reset":raise ValueError("invalid module reset")
        return {"reset":True}
    if action=="diagnostics-report":
        import re
        fields=value.split()
        if len(fields)<32 or fields[0]!="diagnostic-report" or not re.fullmatch(r"[0-9a-f]{64}",fields[1]):
            raise ValueError("invalid diagnostics report")
        def counter(i):return str(integer(int(fields[i]),0,2**64-1))
        generation=str(integer(int(fields[2]),1,2**64-1))
        names=("local_read","lan_read","packed_ram","decoded_ram","disk_cache","promoted_ram","batch_processing","preview_delivery","failed_batch")
        def totals(i):return dict(zip(("samples","bytes","elapsed_us"),(counter(i),counter(i+1),counter(i+2))))
        stages={name:totals(4+i*3) for i,name in enumerate(names)}
        count=integer(int(fields[31]),0,16)
        if len(fields)!=32+count*7:raise ValueError("invalid slow block count")
        blocks=[]
        for i in range(count):
            at=32+i*7
            ordinal=integer(int(fields[at]),0,3999999)
            if any(b["ordinal"]==ordinal for b in blocks):raise ValueError("duplicate block")
            blocks.append({"ordinal":ordinal,"local":totals(at+1),"lan":totals(at+4)})
        return {"revision":fields[1],"generation":generation,"dropped_slow":counter(3),"stages":stages,"slow_blocks":blocks}
    if action=="learning-blocks":
        fields=value.split()
        if len(fields)<2 or fields[0]!="learning-blocks":raise ValueError("invalid Learning blocks")
        count=integer(int(fields[1]),0,16)
        if len(fields)!=2+3*count:raise ValueError("invalid Learning count")
        rows=[]
        for i in range(count):
            n,a,b=map(int,fields[2+3*i:5+3*i])
            if not (0<=n<4000000 and 0<=a<=8 and 0<=b<=8 and max(a,b)>=3) or any(row["ordinal"]==n for row in rows):
                raise ValueError("invalid Learning evidence")
            rows.append({"ordinal":n,"local":a,"lan":b})
        return {"blocks":rows}
    if action=="scan-depth":
        fields=value.split()
        if len(fields)!=2 or fields[0]!="depth":raise ValueError("invalid scan depth")
        return {"depth":integer(int(fields[1]),1,5)}
    if action=="scan-report":
        if value=="scan absent":return {"state":"unscanned"}
        fields=value.split()
        if len(fields)!=6 or fields[0]!="scan":raise ValueError("invalid scan report")
        depth,visited,skipped,files,bytes_=map(int,fields[1:])
        if not (1<=depth<=5 and 0<=skipped<=visited<=250000 and 0<=files<=visited and 0<=bytes_<2**128):
            raise ValueError("invalid scan counters")
        return {"state":"scanned","depth":depth,"visited":visited,"skipped_links":skipped,"files":files,"logical_bytes":str(bytes_)}
    if action=="cancel-queued":
        fields=value.split()
        if len(fields)!=3 or fields[0]!="cancelled":raise ValueError("invalid cancellation")
        return {"candidates":integer(int(fields[1]),0,1024),"advice":integer(int(fields[2]),0,1000000)}
    if action=="application-status":
        fields=value.split()
        if len(fields)!=4 or fields[0]!="application" or fields[1] not in ("closed","selected","prepared") or fields[3]!="unavailable":
            raise ValueError("invalid portable application status")
        generation=integer(int(fields[2]),0,2**64-1)
        if fields[1]=="prepared" and generation==0:raise ValueError("missing preview generation")
        return {"preview":fields[1],"generation":str(generation),"native":"unavailable"}
    if action=="home-status":
        if value!="home unavailable none 0":raise ValueError("invalid portable Home status")
        return {"state":"unavailable","ownership":"none","generation":0}
    if action=="archive-switch-status":
        fields=value.split()
        if len(fields)!=4 or fields[0]!="switch-status" or fields[1] not in ("verified","unprepared") or fields[2] not in ("0","1"):
            raise ValueError("invalid switch status")
        ordinal=None if fields[3]=="-" else integer(int(fields[3]),0,2**32-1)
        if fields[1]=="verified" and ordinal is None:raise ValueError("missing verified member")
        return {"verified":fields[1]=="verified","blocked":fields[2]=="1","ordinal":ordinal}
    if action=="guard-status":
        fields=value.split()
        if len(fields)!=6 or fields[0]!="guard" or any(v not in ("0","1") for v in fields[1:5]) or fields[5]!="unavailable":
            raise ValueError("invalid guard status")
        manual,busy,pressure,blocked=(v=="1" for v in fields[1:5])
        if blocked!=(manual or busy or pressure):
            raise ValueError("inconsistent guard status")
        return {"manual_pause":manual,"foreground_busy":busy,"pressure":pressure,"maintenance_blocked":blocked,"native":"unavailable"}
    if action in ("inventory-status","inventory-save"):
        parts=value.split()
        if len(parts)==2 and parts[0]=="saved":
            return {"state":"saved","count":integer(int(parts[1]),0,1000000)}
        if action=="inventory-status" and value in ("unconfigured","unsaved","unavailable"):
            return {"state":value,"count":0}
        raise ValueError("invalid inventory status")
    if action=="inventory-page":
        fields=value.split()
        if len(fields)<3:
            raise ValueError("invalid inventory page")
        start=integer(int(fields[0]),0,1000000)
        total=integer(int(fields[1]),0,1000000)
        count=integer(int(fields[2]),0,16)
        if start>total or count>total-start or len(fields)!=3+count or (count==0 and start<total):
            raise ValueError("invalid inventory page bounds")
        entries=[]
        for field in fields[3:]:
            size,path=field.split(":",1)
            if not path or len(path)>7600:
                raise ValueError("invalid inventory path")
            decoded=bytes.fromhex(path).decode("utf-8")
            if not decoded or chr(0) in decoded:
                raise ValueError("invalid inventory entry")
            entries.append({"path":decoded,"bytes":None if size=="-" else str(integer(int(size),0,2**64-1))})
        return {"start":start,"total":total,"entries":entries}
    if action=="inventory-entry":
        if value=="end":
            return {"end":True}
        size,path=value.split(" ",1)
        if not path or len(path)>7600:
            raise ValueError("invalid inventory path")
        decoded=bytes.fromhex(path).decode("utf-8")
        if not decoded or chr(0) in decoded:
            raise ValueError("invalid inventory entry")
        return {"end":False,"bytes":None if size=="-" else str(integer(int(size),0,2**64-1)),"path":decoded}
    if action=="library":
        items=[]
        seen=set()
        for item in value.split():
            ident,size,name=item.split(":",2)
            ident=integer(int(ident),0,23)
            size=integer(int(size),1,2**32-1)
            if ident in seen or not name:
                raise ValueError("invalid backend library entry")
            seen.add(ident)
            items.append({"id":ident,"size":size,"name":name,"source":"local_fixture","format":"zstd"})
        return items
    if action=="archive-mirror-status":
        fields=value.split()
        if len(fields)!=4 or fields[0]!="mirror" or fields[1] not in ("0","1"):
            raise ValueError("invalid sparse mirror status")
        used,records=map(int,fields[2:])
        if not (0<=used<=2**64-1 and 0<=records<=256000000) or (fields[1]=="0" and (used or records)):
            raise ValueError("invalid sparse mirror accounting")
        return {"available":fields[1]=="1","used_bytes":str(used),"records":records}
    if action in ("title-playgo-get","title-playgo-set"):
        fields=value.split()
        if len(fields)!=3 or fields[0]!="playgo" or fields[1] not in ("0","1") or fields[2] not in ("stored","unavailable"):
            raise ValueError("invalid PlayGo preference response")
        if action=="title-playgo-set" and fields[2]!="stored":
            raise ValueError("PlayGo preference not saved")
        return {"enabled":fields[1]=="1","storage_available":fields[2]=="stored","applied":False}
    if action=="title-profile-get":
        import re
        if value in ("missing","unavailable"):
            return {"state":value}
        fields=value.split()
        if len(fields)!=2 or fields[0]!="saved" or not re.fullmatch(r"[01]{7}",fields[1]):
            raise ValueError("invalid profile response")
        keys=("automatic","reconnect","dual_ram","learning","assistance","local_baseline","server_assistance")
        return {"state":"saved","profile":dict(zip(keys,(b=="1" for b in fields[1])))}
    if action=="title-profile-set":
        if value!="saved":raise ValueError("invalid save response")
        return {"state":"saved"}
    if action=="archive-bitmap-status":
        fields=value.split()
        if len(fields)!=2 or fields[0]!="bitmap":raise ValueError("invalid bitmap response")
        return {"bytes":integer(int(fields[1]),0,500000)}
    if action=="archive-compact-state":
        if value not in ("compacted 0","compacted 1"):raise ValueError("invalid compact response")
        return {"changed":value=="compacted 1"}
    if action=="archive-title-cache-status":
        fields=value.split()
        if len(fields)!=4 or fields[0]!="title-cache" or fields[1] not in ("0","1"):
            raise ValueError("invalid title state")
        total,present=map(int,fields[2:])
        if not (0<=present<=total<=4000000) or (fields[1]=="0" and (total or present)):
            raise ValueError("invalid title cache accounting")
        return {"available":fields[1]=="1","blocks":total,"present":present}
    if action=="archive-rebuild-state":
        if value!="rebuilt":
            raise ValueError("invalid title rebuild response")
        return {"state":"rebuilt"}
    if action=="archive-rebuild-all-state":
        fields=value.split()
        if len(fields)!=2 or fields[0]!="rebuilt-all":raise ValueError("invalid all-title rebuild response")
        return {"titles":integer(int(fields[1]),0,64)}
    if action=="archive-reclaim-state":
        fields=value.split()
        if len(fields)!=2 or fields[0]!="reclaimed":raise ValueError("invalid reclaim response")
        released=integer(int(fields[1]),0,2**64-1)
        return {"released_bytes":str(released)}
    if action=="archive-advice-config":
        if value not in ("advice 0","advice 1"):
            raise ValueError("invalid advice state")
        return {"enabled":value=="advice 1"}
    if action=="archive-prefetch-step":
        fields=value.split()
        if len(fields)!=2 or fields[0]!="prefetch-step" or fields[1] not in ("idle","paused","stale","warmed","failed"):
            raise ValueError("invalid prefetch step")
        return {"state":fields[1]}
    if action=="archive-advice-step":
        fields=value.split()
        if len(fields)!=3 or fields[0]!="advice-step" or fields[1] not in ("paused","idle","written","existing","denied"):
            raise ValueError("invalid assistance step")
        return {"state":fields[1],"pending":integer(int(fields[2]),0,16)}
    if action in ("archive-profile","archive-candidate-local"):
        if value!=("profile" if action=="archive-profile" else "candidate"):
            raise ValueError("invalid archive acknowledgement")
        return {"applied":True}
    if action=="archive-copies":
        fields=value.split()
        if len(fields)<2 or len(fields)>514 or fields[0]!="copies":
            raise ValueError("invalid archive copies")
        pending=integer(int(fields[1]),0,8192)
        rows=[]
        for field in fields[2:]:
            v,s,available,network,completed,verified,failed,rate=map(int,field.split(":"))
            if not (0<=v<4096 and 0<=s<16 and available in (0,1) and network in (0,1)
                and all(0<=n<=2**64-1 for n in (completed,verified,failed,rate))):
                raise ValueError("invalid archive copy statistics")
            rows.append({"volume":v,"side":s,"available":bool(available),"network":bool(network),
                         "completed":str(completed),"bytes":str(verified),"failed":str(failed),"bytes_per_second":str(rate)})
        return {"pending":pending,"copies":rows}
    if action=="archive-assist":
        fields=value.split()
        if len(fields)!=4 or fields[0]!="assist":
            raise ValueError("invalid assistance result")
        return dict(zip(("written","existing","denied"),[integer(int(v),0,1000000) for v in fields[1:]]))
    if action=="archive-close":
        if value!="closed":
            raise ValueError("invalid archive close state")
        return {"state":"closed"}
    if action=="title-icon":
        if value=="absent":
            return {"image":None}
        if not 1<=len(value)<=2097152:
            raise ValueError("invalid icon length")
        raw=bytes.fromhex(value)
        if len(raw)<33 or raw[:16]!=b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR":
            raise ValueError("invalid icon header")
        if not all(1<=int.from_bytes(raw[i:i+4],"big")<=2048 for i in (16,20)):
            raise ValueError("invalid icon dimensions")
        return {"image":"data:image/png;base64,"+base64.b64encode(raw).decode("ascii")}
    if action=="folder-status":
        if value not in ("present","unavailable"):
            raise ValueError("invalid folder state")
        return {"state":value}
    if action in ("package-library","folder-library"):
        fields=value.split()
        if len(fields)!=3 or fields[0]!=("packages" if action=="package-library" else "folders"):
            raise ValueError("invalid package catalogue")
        return {"generation":integer(int(fields[1]),1,2**53-1),"count":integer(int(fields[2]),0,4096)}
    if action=="package-page":
        fields=value.split()
        if len(fields)<4 or fields[0]!="packages-page":
            raise ValueError("invalid package page")
        generation=integer(int(fields[1]),1,2**53-1)
        start=integer(int(fields[2]),0,4096)
        total=integer(int(fields[3]),0,4096)
        if start>total or len(fields)!=4+min(16,total-start):
            raise ValueError("invalid package page bounds")
        entries=[]
        seen=set()
        for ordinal,field in enumerate(fields[4:],start):
            parts=field.split(":")
            if len(parts) not in (7,8):
                raise ValueError("invalid package record")
            ident,fmt,container,size,content,title,encoded=parts[:7]
            location=parts[7] if len(parts)==8 else "local"
            if location not in ("local","ssd","usb"):
                raise ValueError("invalid package location")
            if int(ident)!=ordinal or fmt not in ("pkg","fpkg") or container not in ("ps5","ps4","patch","unknown") or not 1<=len(encoded)<=7600:
                raise ValueError("invalid package entry")
            path=bytes.fromhex(encoded).decode("utf-8")
            if not path or chr(0) in path or path in seen:
                raise ValueError("invalid package path")
            if content!="-" and (not 1<=len(content)<=36 or not content.isascii() or not all(c.isalnum() or c in "-_" for c in content)):
                raise ValueError("invalid package content ID")
            if title!="-" and (len(title)!=9 or title[:4] not in ("PPSA","CUSA") or not title[4:].isascii() or not title[4:].isdigit()):
                raise ValueError("invalid package title ID")
            seen.add(path)
            entries.append({"ordinal":ordinal,"format":fmt,"container":container,"bytes":str(integer(int(size),0,2**64-1)),
                            "content_id":None if content=="-" else content,"title_id":None if title=="-" else title,"path":path,"location":location})
        return {"generation":generation,"start":start,"total":total,"entries":entries}
    if action=="package-status":
        if value not in ("header-matched","unreadable","changed","missing"):
            raise ValueError("invalid package status")
        return {"state":value,"launch_available":False}
    if action=="archive-library":
        fields=value.split()
        if len(fields)!=4 or fields[0]!="catalog" or fields[3] not in ("0","1"):
            raise ValueError("invalid archive catalogue")
        return {"generation":integer(int(fields[1]),1,2**53-1),
                "count":integer(int(fields[2]),0,4096),"configured":fields[3]=="1"}
    if action in ("archive-library-page","folder-page"):
        fields=value.split()
        if len(fields)<4 or fields[0]!=("catalog-page" if action=="archive-library-page" else "folders-page"):
            raise ValueError("invalid archive catalogue page")
        generation=integer(int(fields[1]),1,2**53-1)
        start=integer(int(fields[2]),0,4096)
        total=integer(int(fields[3]),0,4096)
        if start>total or len(fields)!=4+min(16,total-start):
            raise ValueError("invalid archive catalogue page bounds")
        entries=[]
        seen=set()
        for ordinal,field in enumerate(fields[4:],start):
            parts=field.split(":")
            if len(parts) not in (3,5):
                raise ValueError("invalid title record")
            ident,fmt,encoded=parts[:3]
            location,metadata=parts[3:] if len(parts)==5 else ("local","-")
            formats=("zstd","lz4","unavailable") if action=="archive-library-page" else ("folder",)
            if int(ident)!=ordinal or fmt not in formats or location not in ("local","ssd","usb") or not 1<=len(encoded)<=7600:
                raise ValueError("invalid archive catalogue entry")
            path=bytes.fromhex(encoded).decode("utf-8")
            if not path or chr(0) in path or path in seen:
                raise ValueError("invalid archive catalogue path")
            seen.add(path)
            entries.append({"ordinal":ordinal,"format":None if fmt=="unavailable" else fmt,"path":path,
                            "location":location,**title_fields(metadata)})
        return {"generation":generation,"start":start,"total":total,"entries":entries}
    if action in ("archive-mode","archive-refresh","archive-idle-refresh"):
        fields=value.split()
        if len(fields)!=3 or fields[0]!="mode" or fields[1] not in ("geometry","unavailable","single","dual","multi","loose") or fields[2] not in ("none","paused","idle","waiting","checking","added","reopened","rejected","retry"):
            raise ValueError("invalid archive mode")
        return {"mode":fields[1],"refresh":fields[2]}
    if action=="archive-title-sources":
        fields=value.split()
        if len(fields)!=7 or fields[0]!="title-sources" or fields[1] not in ("unprepared","partial","unavailable","single","dual","multi"):
            raise ValueError("invalid title source status")
        referenced,verified,available,pending,missing=map(int,fields[2:])
        if not (0<=available<=verified<=referenced<=4096 and 0<=pending<=512 and 0<=missing<=512):
            raise ValueError("invalid title source counts")
        mode=fields[1]
        if mode=="unprepared" and any((referenced,verified,available,pending,missing)):
            raise ValueError("invalid unprepared title")
        if mode in ("single","dual","multi") and not (referenced>0 and available==verified==referenced):
            raise ValueError("incomplete title source mode")
        if mode=="unavailable" and not (referenced>0 and verified==referenced and available<referenced):
            raise ValueError("invalid unavailable title")
        return {"mode":mode,"referenced":referenced,"verified":verified,"available":available,"pending":pending,"missing_copies":missing}
    if action=="archive-layout-status":
        fields=value.split()
        if len(fields)!=7 or fields[0]!="layout" or fields[1] not in ("disk","memory","unprepared") or fields[2] not in ("0","1"):
            raise ValueError("invalid layout status")
        size,local,network,rejected=map(int,fields[3:])
        if not (0<=size<=512*1024*1024 and all(0<=n<=30 for n in (local,network,rejected))):
            raise ValueError("invalid layout counters")
        return {"storage":fields[1],"reused":fields[2]=="1","bytes":str(size),"local":local,"network":network,"rejected":rejected}
    if action=="archive-prepare":
        fields=value.split()
        if len(fields)!=15 or fields[0]!="prepared" or fields[1] not in ("zstd","lz4"):
            raise ValueError("invalid prepared archive state")
        values=list(map(int,fields[2:]))
        if any(v<0 or v>2**64-1 for v in values):
            raise ValueError("invalid archive counters")
        files,chunks,volumes,_,logical,_,mapped,empty,loose,blocks,referenced,mapped_bytes,_=values
        if mapped+empty+loose!=files or referenced>volumes or mapped_bytes>logical:
            raise ValueError("invalid prepared catalogue accounting")
        if fields[1]=="zstd" and (blocks!=chunks or loose!=0 or mapped_bytes!=logical):
            raise ValueError("invalid ZSTD catalogue accounting")
        return {"state":"prepared","format":fields[1],**dict(zip(
            ("files","chunks","volumes","index_bytes","logical_bytes","elapsed_us","mapped_files",
             "empty_files","loose_files","block_references","referenced_volumes","mapped_logical_bytes",
             "referenced_stored_bytes"),map(str,values)))}
    if action=="archive-page":
        fields=value.split()
        if not fields or fields[0]!="page" or len(fields)>4:
            raise ValueError("invalid archive page")
        entries=[]
        for field in fields[1:]:
            ordinal,length,packed,name=field.split(":",3)
            ordinal=integer(int(ordinal),0,2**32-1)
            length=integer(int(length),0,2**64-1)
            if packed not in ("0","1") or not 1<=len(name)<=2046:
                raise ValueError("invalid archive entry")
            entries.append({"ordinal":ordinal,"length":str(length),"packed":packed=="1",
                            "name":bytes.fromhex(name).decode("utf-8")})
        return entries
    if action=="archive-select":
        fields=value.split()
        if len(fields)!=14 or fields[0]!="selected" or fields[8] not in ("geometry","unavailable","single","dual","multi","loose"):
            raise ValueError("invalid selected member")
        values=list(map(int,fields[1:8]+fields[9:]))
        if any(v<0 or v>2**64-1 for v in values) or values[2] not in (0,1):
            raise ValueError("invalid selected member counters")
        if values[9] not in (0,1) or values[10] not in (0,1):
            raise ValueError("invalid cache state")
        if fields[8]=="loose" and (values[2]!=0 or values[1]==0 or any(values[3:6])):
            raise ValueError("invalid loose member state")
        return {"mode":fields[8],**dict(zip(("ordinal","logical_bytes","packed","blocks","volumes","stored_bytes",
            "elapsed_us","packed_ram","decoded_ram","disk_enabled","learning_enabled","workers"),map(str,values)))}
    if action=="archive-read":
        fields=value.split()
        if len(fields)!=7 or fields[0]!="read":
            raise ValueError("invalid archive read")
        values=list(map(int,fields[1:]))
        if any(v<0 or v>2**64-1 for v in values) or not 1<=values[0]<=1048576:
            raise ValueError("invalid archive read counters")
        return dict(zip(("bytes","elapsed_us","source_reads","packed_hits","decoded_hits","disk_hits"),map(str,values)))
    if action=="copy-info":
        return {"copies":integer(int(value),0,16)}
    if action in ("copy-status","copy-verify"):
        if action=="copy-status" and value in ("unconfigured","ready","failed"):
            return {"state":value}
        fields=value.split()
        if len(fields)!=6 or fields[0]!="matched":
            raise ValueError("invalid copy result")
        size,ranges,available=map(int,fields[1:4])
        mode=fields[4]
        failures=int(fields[5])
        expected_mode="unavailable" if available==0 else "single" if available==1 else "dual" if available==2 else "multi"
        if (not 0<=size<=2**64-1 or ranges!=(size+1048575)//1048576
            or not 1<=available<=16 or mode!=expected_mode or not 0<=failures<=2**64-1):
            raise ValueError("invalid copy accounting")
        return {"state":"matched","bytes":str(size),"ranges":str(ranges),
                "available":available,"mode":mode,"failures":str(failures)}
    if action in ("archive-info","archive-open","archive-switch-local"):
        if value not in ("absent","zstd","lz4","unavailable"):
            raise ValueError("invalid archive format observation")
        return {"configured":value!="absent","format":value if value in ("zstd","lz4") else None}
    if action in ("archive-status","archive-audit"):
        if action=="archive-status" and value in ("unconfigured","ready","failed"):
            return {"state":value}
        fields=value.split()
        if len(fields)!=13 or fields[0]!="report" or fields[1] not in ("zstd","lz4"):
            raise ValueError("invalid archive report")
        keys=("files","chunks","volumes","index_bytes","logical_bytes",
              "raw_blocks","compressed_blocks","referenced_stored_bytes",
              "referenced_logical_bytes","loose_files","decode_checked")
        values=list(map(int,fields[2:]))
        if any(v<0 or v>2**64-1 for v in values):
            raise ValueError("invalid archive counter")
        r=dict(zip(keys,values))
        if r["decode_checked"] not in (0,1) or r["loose_files"]>r["files"]:
            raise ValueError("invalid archive accounting")
        r["decode_checked"]=bool(r["decode_checked"])
        # Keep exact large integer values as decimal strings in browser JSON.
        for key in keys[:-1]:
            r[key]=str(r[key])
        return {"state":"report","format":fields[1],**r}
    if action in ("compare-status","compare-member"):
        if action=="compare-status" and value in ("unconfigured","ready","failed"):
            return {"state":value}
        fields=value.split()
        if len(fields)==5 and fields[0]=="matched-batch":
            count,size,windows,elapsed=map(int,fields[1:])
            minimum=(size+1048575)//1048576
            if (not 2<=count<=4096 or not 0<=size<=count*(2**64-1)
                or not minimum<=windows<=minimum+count-1
                or not 0<=elapsed<=2**64-1):
                raise ValueError("invalid batch comparison accounting")
            return {"state":"matched","members":count,"bytes":str(size),
                    "windows":str(windows),"elapsed_us":str(elapsed)}
        if len(fields)!=4 or fields[0]!="matched":
            raise ValueError("invalid comparison response")
        size,windows,elapsed=map(int,fields[1:])
        if any(v<0 or v>2**64-1 for v in (size,windows,elapsed)) or windows!=(size+1048575)//1048576:
            raise ValueError("invalid comparison accounting")
        return {"state":"matched","bytes":str(size),"windows":str(windows),"elapsed_us":str(elapsed)}
    if action=="cache-status":
        if value=="disabled":
            return {"enabled":False}
        fields=value.split()
        if len(fields)!=7 or fields[0]!="enabled":
            raise ValueError("invalid cache status")
        values=list(map(int,fields[1:]))
        if any(v<0 or v>2**64-1 for v in values):
            raise ValueError("invalid cache counter")
        keys=("used_bytes","free_bytes","remaining_writes","disk_hits","misses","errors")
        return {"enabled":True,**dict(zip(keys,map(str,values)))}
    if action=="cache-store":
        values=list(map(int,value.split()))
        if len(values)!=3 or any(v<0 or v>5 for v in values) or sum(values)!=5:
            raise ValueError("invalid generated cache result")
        return dict(zip(("written","existing","denied"),values))
    if action=="settings-mode":
        if value not in ("session","saved","unsaved"):
            raise ValueError("invalid settings mode")
        return {"mode":value}
    if action=="snapshot":
        fields=value.split("|")
        if len(fields)!=3:
            raise ValueError("invalid combined snapshot")
        status,source,geometry=(decode_response(kind,"OK "+part)
            for kind,part in zip(("status","source-status","geometry-status"),fields))
        if source["length"]!=geometry["volume_bytes"]:
            raise ValueError("inconsistent source and geometry lengths")
        return {"status":status,"source":source,"geometry":geometry}
    if action=="status":
        keys=("configured_workers","active_workers","ram_used_bytes","ram_capacity_bytes","source_frame_reads","ram_hits","delivered_bytes","pressure","library_generation","library_visited","library_errors","library_truncated","configured_ram_bytes","verified_reads","rejected_reads","last_read_us",
              "packed_ram_bytes","decoded_ram_bytes","packed_ram_hits","decoded_ram_hits",
              "source_digest_checks","completed_batches","learning_reads","learning_slow_reads",
              "learning_entries","learning_limit","learning_wait_us")
        values=list(map(int,value.split()))
        if len(values)!=len(keys) or any(v<0 for v in values):
            raise ValueError("invalid backend status")
        result=dict(zip(keys,values))
        if result["pressure"] not in (0,1) or result["library_truncated"] not in (0,1):
            raise ValueError("invalid backend flags")
        if not 1<=result["active_workers"]<=result["configured_workers"]<=4:
            raise ValueError("invalid worker count")
        if not result["ram_used_bytes"]<=result["ram_capacity_bytes"]<=result["configured_ram_bytes"]:
            raise ValueError("invalid RAM accounting")
        if (result["packed_ram_bytes"]+result["decoded_ram_bytes"]!=result["ram_used_bytes"]
            or result["packed_ram_hits"]+result["decoded_ram_hits"]!=result["ram_hits"]
            or result["learning_slow_reads"]>result["learning_reads"]
            or result["learning_entries"]>min(result["learning_reads"],result["learning_limit"])
            or result["learning_reads"]>result["source_digest_checks"]
            or result["source_digest_checks"]>result["source_frame_reads"]):
            raise ValueError("invalid controller accounting")
        result["pressure"]=bool(result["pressure"])
        result["library_truncated"]=bool(result["library_truncated"])
        return result
    if action=="geometry-status":
        keys=("volumes","extents","volume_bytes","referenced_bytes","covered_bytes",
              "overlap_bytes","uncovered_bytes","gaps","duplicate_extents")
        values=list(map(int,value.split()))
        # The generated local fixture is far below JS safe integer limits.
        if len(values)!=len(keys) or any(v<0 or v>2**53-1 for v in values):
            raise ValueError("invalid geometry status")
        r=dict(zip(keys,values))
        if (not 1<=r["volumes"]<=4096 or r["extents"]>1000000
            or r["covered_bytes"]+r["uncovered_bytes"]!=r["volume_bytes"]
            or r["covered_bytes"]+r["overlap_bytes"]!=r["referenced_bytes"]
            or r["duplicate_extents"]>r["extents"]):
            raise ValueError("invalid geometry accounting")
        return r
    if action=="source-status":
        keys=("length","successful_reads","failed_reads","consecutive_failures",
              "physical_bytes","total_read_us","last_read_present","last_read_us",
              "recovery_attempts","recovery_successes","recovery_failures","recovery_error")
        values=list(map(int,value.split()))
        if len(values)!=len(keys) or any(v<0 or v>2**64-1 for v in values):
            raise ValueError("invalid source status")
        r=dict(zip(keys,values))
        if (not r["length"] or r["last_read_present"] not in (0,1)
            or r["recovery_error"] not in (0,1)
            or r["consecutive_failures"]>r["failed_reads"]
            or r["recovery_successes"]+r["recovery_failures"]!=r["recovery_attempts"]
            or (not r["last_read_present"] and r["last_read_us"]!=0)
            or r["last_read_us"]>r["total_read_us"]):
            raise ValueError("invalid source accounting")
        r["last_read_us"]=r["last_read_us"] if r.pop("last_read_present") else None
        r["recovery_error"]=bool(r["recovery_error"])
        r["state"]=("failure_recorded" if r["consecutive_failures"] or r["recovery_error"]
            else "last_read_succeeded" if r["successful_reads"] else "no_read_observed")
        r["source"]="generated"
        return r
    if action=="dataset-status":
        keys=("verified_reads","rejected_reads","delivered_bytes","last_read_us")
        values=list(map(int,value.split()))
        if len(values)!=len(keys) or any(v<0 or v>2**64-1 for v in values):
            raise ValueError("invalid dataset status")
        verified,rejected,delivered,last=values
        if not verified and (delivered or last):
            raise ValueError("invalid dataset accounting")
        if delivered>verified*1048576:
            raise ValueError("invalid dataset byte count")
        return dict(zip(keys,values))
    if action=="read":
        size,ms=value.split()
        size,ms=int(size),float(ms)
        if not 0<=size<=1048576 or not math.isfinite(ms) or ms<0:
            raise ValueError("invalid backend read result")
        return {"bytes":size,"ms":ms,"matched_original":True}
    expected={"settings":"settings","clear":"cleared","pressure":"pressure","maintenance":"maintenance"}
    if action not in expected or value!=expected[action]:
        raise ValueError("unexpected backend acknowledgement")
    return {"applied":True}

def valid_host(values,port):
    # Accept only the canonical numeric loopback URL and a single header.
    return values == [f"127.0.0.1:{port}"] or (port == 80 and values == ["127.0.0.1"])

def network_path(path,allow_empty=False):
    if allow_empty and path=="":
        return path
    if not isinstance(path,str) or not path or len(path.encode("utf-8"))>4096:
        raise ValueError("invalid server path")
    if any(not p or p in (".","..") or any(c in (":",chr(92)) or ord(c)<32 or ord(c)==127 for c in p) for p in path.split("/")):
        raise ValueError("invalid server path")
    return path

def private_network_ipv4(ip):
    return any(ip in ipaddress.IPv4Network(net) for net in
               ("10.0.0.0/8","172.16.0.0/12","192.168.0.0/16","127.0.0.0/8","169.254.0.0/16"))

def network_host(host,enabled):
    import re
    if not isinstance(host,str):
        raise ValueError("invalid LAN server name")
    if not enabled and host=="":return ""
    try:ip=ipaddress.IPv4Address(host)
    except ValueError:
        # A DNS name is a preference, not a transport endpoint. Validate
        # syntax without doing DNS during config loading or saving.
        if len(host)>253 or not host.isascii() or not all(
            re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?",label)
            for label in host.split(".")) or not any(c.isalpha() for c in host):
            raise ValueError("invalid LAN server name")
        return host.lower()
    if not private_network_ipv4(ip):raise ValueError("Use a private LAN IPv4 address")
    return str(ip)

def resolve_network_endpoint(host,port):
    import socket
    host=network_host(host,True)
    try:ip=ipaddress.IPv4Address(host)
    except ValueError:
        # The OS resolver supplies IPv4 candidates. Never pass an unresolved
        # hostname to the transport or connect to a public address.
        rows=socket.getaddrinfo(host,port,socket.AF_INET,socket.SOCK_STREAM,socket.IPPROTO_TCP)
        for _,_,_,_,address in rows:
            ip=ipaddress.IPv4Address(address[0])
            if private_network_ipv4(ip):return f"{ip}:{port}"
        raise ValueError("Server name has no private LAN IPv4 address")
    return f"{ip}:{port}"

def network_config(obj):
    if set(obj)-{"scan_depth","timeout_sec","reconnect","workers","ram_mib","prefetch","cache_limit_mib","debug","logging","notifications","playgo"}!={"action","enabled","host","port","root"} or type(obj["enabled"]) is not bool:
        raise ValueError("invalid network settings")
    if any(type(obj.get(key,default)) is not bool for key,default in (("reconnect",True),("prefetch",True),("debug",False),("logging",False),("notifications",True),("playgo",True))):
        raise ValueError("invalid network boolean setting")
    address=network_host(obj["host"],obj["enabled"])
    return {"enabled":obj["enabled"],"host":address,"port":integer(obj["port"],1,65535),
            "root":network_path(obj["root"],allow_empty=True),"scan_depth":integer(obj.get("scan_depth",5),1,10),
            "timeout_sec":integer(obj.get("timeout_sec",10),1,60),"reconnect":obj.get("reconnect",True),
            "workers":integer(obj.get("workers",4),1,8),"ram_mib":integer(obj.get("ram_mib",128),32,512),
            "prefetch":obj.get("prefetch",True),"cache_limit_mib":integer(obj.get("cache_limit_mib",1024),32,4096),
            "debug":obj.get("debug",False),"logging":obj.get("logging",False),"notifications":obj.get("notifications",True),"playgo":obj.get("playgo",True)}

def network_manifest(data,root,scan_depth=5,folders=None):
    scan_depth=integer(scan_depth,1,10)
    value=json.loads(data,object_pairs_hook=unique_object)
    if not isinstance(value,list) or len(value)>100000:
        raise ValueError("invalid BNP2 manifest")
    files={}
    for row in value:
        if not isinstance(row,dict):
            raise ValueError("invalid BNP2 manifest row")
        path=network_path(row.get("path"))
        if path in files:
            raise ValueError("duplicate BNP2 path")
        size=integer(row.get("size"),0,2**63-1)
        files[path]=size
    candidates=[]
    for path in sorted(files):
        parent,_,name=path.rpartition("/")
        if name not in ("ampr_zstd.index","ampr_assets.index"):
            continue
        if root and parent!=root and not parent.startswith(root+"/"):
            continue
        relative=parent[len(root):].lstrip("/") if root else parent
        prefix=parent+"/" if parent else ""
        param=prefix+"sce_sys/param.json"
        if param not in files or not 1<=files[param]<=65536 or files[path]<8:
            continue
        # Browse only branches containing supported title candidates. The
        # catalogue depth does not hide a navigable deeper branch.
        if folders is not None and relative:
            child=relative.split("/",1)[0]
            folders.add(root+"/"+child if root else child)
            if len(folders)>4096:raise ValueError("network folder budget")
        if relative and len(relative.split("/"))>scan_depth:
            continue
        candidates.append((path,param,files[path]))
        if len(candidates)>4096:
            raise ValueError("network title catalogue exceeds limit")
    return candidates

def read_network_settings(root):
    path=root/"network-settings.v1.json"
    try:
        fd=os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK)
    except FileNotFoundError:
        return None
    with os.fdopen(fd,"rb") as stream:
        m=os.fstat(stream.fileno())
        if not stat.S_ISREG(m.st_mode) or m.st_nlink!=1 or m.st_size>16384:
            raise ValueError("invalid private network settings file")
        data=stream.read(16385)
    if len(data)>16384:raise ValueError("network settings size")
    record=json.loads(data,object_pairs_hook=unique_object)
    if not isinstance(record,dict) or set(record)!={"version","settings"} or type(record["version"]) is not int or record["version"]!=1 or not isinstance(record["settings"],dict) or "action" in record["settings"]:
        raise ValueError("invalid network settings record")
    return network_config({"action":"network-config",**record["settings"]})

def write_network_settings(root,config):
    config=network_config({"action":"network-config",**config})
    path=root/"network-settings.v1.json"
    try:
        m=path.lstat()
        if not stat.S_ISREG(m.st_mode) or m.st_nlink!=1:
            raise ValueError("unsafe network settings destination")
    except FileNotFoundError:
        pass
    fd,tmp=tempfile.mkstemp(prefix=".network-settings-",suffix=".pending",dir=root)
    try:
        with os.fdopen(fd,"w",encoding="utf-8") as stream:
            json.dump({"version":1,"settings":config},stream,sort_keys=True)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(tmp,path)
        dirfd=os.open(root,os.O_RDONLY|os.O_DIRECTORY)
        try:os.fsync(dirfd)
        finally:os.close(dirfd)
    finally:
        if os.path.exists(tmp):os.unlink(tmp)

class NetworkLibrary:
    """Explicit session catalogue, with the existing Rust BNP2 transport."""
    def __init__(self,backend,log_root=None,settings_root=None):
        self.backend=backend
        self.settings_root=None if settings_root is None else Path(settings_root)
        self.settings_state="session" if self.settings_root is None else "empty"
        self.log_path=None if log_root is None else Path(log_root)/"network-session.jsonl"
        self.log_state="unconfigured" if self.log_path is None else "ready"
        self.config={"enabled":False,"host":"","port":18773,"root":"","scan_depth":5,"timeout_sec":10,"reconnect":True,"workers":4,"ram_mib":128,"prefetch":True,"cache_limit_mib":1024,"debug":False,"logging":False}
        self.generation=0
        self.resolved_endpoint=None
        self.state="disabled"
        self.entries=[]
        self.details={}
        self.folders=[]
        self.events=[]
        if self.settings_root is not None:
            saved=read_network_settings(self.settings_root)
            if saved is not None:
                self.apply_config(saved)
                self.settings_state="saved"
    def record(self,event):
        # Session diagnostics are bounded and omit hosts, paths and title IDs.
        row={"event":event,"generation":self.generation,"count":len(self.entries)}
        self.events.append(row)
        del self.events[:-128]
        if self.config.get("logging") and self.log_path is not None:
            data=(json.dumps(row,separators=(",",":"))+"\n").encode()
            fd=None
            try:
                fd=os.open(self.log_path,os.O_WRONLY|os.O_CREAT|os.O_APPEND|os.O_NOFOLLOW|os.O_NONBLOCK,0o600)
                info=os.fstat(fd)
                if not stat.S_ISREG(info.st_mode) or info.st_nlink!=1:
                    raise ValueError("not a private regular log")
                if info.st_size+len(data)>1024*1024:
                    self.log_state="full"
                else:
                    if os.write(fd,data)!=len(data):raise OSError("short log write")
                    self.log_state="ready"
            except (OSError,ValueError):
                self.log_state="unavailable"
            finally:
                if fd is not None:os.close(fd)
    def request(self,command,cap):
        raw=backend_line(self.backend,command,cap,timeout=max(BACKEND_TIMEOUT,6*self.config.get("timeout_sec",10)+5))
        if not raw.startswith("OK "):
            raise ValueError("BNP2 request failed")
        return bytes.fromhex(raw[3:].strip())
    def status(self):
        return {**self.config,"generation":self.generation,"count":len(self.entries),"state":self.state,"settings_state":self.settings_state,"endpoint":self.resolved_endpoint}
    def clear(self,state):
        self.generation+=1
        self.resolved_endpoint=None
        self.entries=[]
        self.details={}
        self.folders=[]
        self.state=state
    def endpoint(self):
        if self.resolved_endpoint is not None:return self.resolved_endpoint
        return resolve_network_endpoint(self.config["host"],self.config["port"])
    def file(self,path,limit):
        address=self.endpoint()
        return self.request("network-file %s %s %d"%(address,path.encode("utf-8").hex(),limit),2*limit+16)
    def apply_config(self,config):
        if config==self.config:return
        if self.config["enabled"]:
            if backend_line(self.backend,"archive-close").strip()!="OK closed":
                raise ValueError("could not close existing archive session")
        self.clear("unscanned" if self.config["enabled"] else "disabled")
        command="network-policy %d %d %d %d %d %d"%(config["timeout_sec"],int(config["reconnect"]),
            config["workers"] if config["enabled"] else 1,config["ram_mib"] if config["enabled"] else 0,
            int(config["enabled"] and config["prefetch"]),config["cache_limit_mib"] if config["enabled"] else 0)
        if backend_line(self.backend,command).strip()!="OK network-policy":
            raise ValueError("network policy rejected")
        self.config=config
        self.clear("unscanned" if config["enabled"] else "disabled")
        self.record("CONFIG_APPLIED")
    def handle(self,obj):
        action=obj.get("action")
        if action=="network-config":
            config=network_config(obj)
            changed=config!=self.config
            self.apply_config(config)
            if self.settings_root is not None and (changed or self.settings_state!="saved"):
                try:
                    write_network_settings(self.settings_root,self.config)
                    self.settings_state="saved"
                except (OSError,ValueError):
                    self.settings_state="unsaved"
                    self.record("SETTINGS_SAVE_FAILED")
            return self.status()
        if action=="network-status" and set(obj)=={"action"}:
            return self.status()
        if action=="network-diagnostics" and set(obj)=={"action"}:
            return {"events":list(self.events),"log_state":self.log_state,"debug":self.config.get("debug",False)}
        if action=="network-test" and set(obj)=={"action"}:
            if not self.config["enabled"]:
                raise ValueError("network disabled")
            import time
            start=time.monotonic()
            try:
                address=self.endpoint()
                data=json.loads(self.request("network-stats "+address,2*65536+16),object_pairs_hook=unique_object)
                if not isinstance(data,dict):raise ValueError("invalid server stats")
                # Only expose bounded neutral numerical counters, never server
                # paths, title IDs or arbitrary data embedded in the response.
                keys=("hits","misses","cache_bytes","budget_bytes","prefetch_bytes","prefetch_blocks","prefetch_hits")
                stats={k:str(integer(data[k],0,2**64-1)) for k in keys if k in data}
                self.record("TEST_OK")
                return {"connected":True,"ms":round((time.monotonic()-start)*1000),"stats":stats,"endpoint":address}
            except (ValueError,OSError,RecursionError):
                self.record("TEST_FAILED")
                raise
        if action=="network-recover" and set(obj)=={"action"}:
            # One guarded recovery step on the currently prepared member.
            # The existing Controller and source admission remain authoritative.
            status=decode_response("archive-switch-status",backend_line(self.backend,"archive-switch-status").strip())
            if not status["verified"]:
                return {"state":"unprepared"}
            if status["blocked"]:
                return {"state":"paused"}
            result=decode_response("archive-refresh",backend_line(self.backend,"archive-refresh "+str(status["ordinal"])).strip())
            self.record("RECOVERY_"+result["refresh"].upper())
            return {"state":result["refresh"],"mode":result["mode"]}
        if action in ("network-preview-old","network-clear-old") and set(obj)=={"action"}:
            fields=backend_line(self.backend,action).strip().split()
            if len(fields)!=4 or fields[:2]!=["OK","old"]:
                raise ValueError("published generation maintenance refused")
            count=integer(int(fields[2]),0,4096)
            size=integer(int(fields[3]),0,2**64-1)
            if action=="network-clear-old":self.record("OLD_GENERATIONS_CLEARED")
            return {"count":count,"bytes":str(size)}
        if action in ("network-preview-pending","network-clear-pending") and set(obj)=={"action"}:
            fields=backend_line(self.backend,action).strip().split()
            if len(fields)!=4 or fields[:2]!=["OK","pending"]:
                raise ValueError("pending index maintenance refused")
            count=integer(int(fields[2]),0,4096)
            size=integer(int(fields[3]),0,2**64-1)
            if action=="network-clear-pending":self.record("PENDING_CLEARED")
            return {"count":count,"bytes":str(size)}
        if action=="network-folders":
            if set(obj)!={"action","generation","start"} or self.state!="connected":
                raise ValueError("invalid network folder request")
            if integer(obj["generation"],1,2**53-1)!=self.generation:
                raise ValueError("stale network folder generation")
            start=integer(obj["start"],0,len(self.folders))
            return {"generation":self.generation,"start":start,"total":len(self.folders),"folders":self.folders[start:start+16]}
        if action=="network-scan" and set(obj)=={"action"}:
            if not self.config["enabled"]:
                raise ValueError("network disabled")
            self.clear("scanning")
            try:
                address=resolve_network_endpoint(self.config["host"],self.config["port"])
                self.resolved_endpoint=address
                raw=self.request("network-manifest "+address,2*4*1024*1024+16)
                folders=set()
                self.entries=network_manifest(raw,self.config["root"],self.config["scan_depth"],folders)
                self.folders=sorted(folders)
                self.state="connected"
                self.record("SCAN_OK")
            except (ValueError,OSError,RecursionError):
                self.clear("unavailable")
                self.record("SCAN_FAILED")
                raise
            return self.status()
        if action=="network-candidate":
            if set(obj)!={"action","generation","ordinal"} or self.state!="connected":
                raise ValueError("invalid network candidate")
            if integer(obj["generation"],1,2**53-1)!=self.generation:
                raise ValueError("stale network candidate")
            ordinal=integer(obj["ordinal"],0,len(self.entries)-1)
            path=self.entries[ordinal][0]
            address=self.endpoint()
            command="archive-candidate-network "+address+" "+path.encode("utf-8").hex()
            if backend_line(self.backend,command).strip()!="OK candidate":
                raise ValueError("network candidate rejected")
            return {"applied":True}
        if action in ("network-page","network-inspect","network-open","network-switch"):
            key="start" if action=="network-page" else "ordinal"
            if set(obj)!={"action","generation",key}:
                raise ValueError("invalid network selection")
            if integer(obj["generation"],1,2**53-1)!=self.generation or self.state!="connected":
                raise ValueError("stale network catalogue")
            start=integer(obj[key],0,len(self.entries))
            if action in ("network-inspect","network-open","network-switch") and start==len(self.entries):
                raise ValueError("invalid network ordinal")
            def detail(i,refresh=False):
                if not refresh and i in self.details:
                    return self.details[i]
                path,param,size=self.entries[i]
                magic=self.file(path,8)
                fmt={b"AMPRZPK1":"zstd",b"AMPRPAK4":"lz4"}.get(magic)
                fields=title_fields(self.file(param,65536).hex())
                row={"ordinal":i,"format":fmt,"path":path,"bytes":str(size),"location":"network",**fields}
                # Never replace the generation's accepted metadata with
                # freshly observed metadata until it has been checked.
                if not refresh:self.details[i]=row
                return row
            if action in ("network-inspect","network-open","network-switch"):
                old=self.details.get(start)
                row=detail(start,True)
                if old is not None and row!=old:
                    self.clear("changed")
                    self.record("METADATA_CHANGED")
                    raise ValueError("network title metadata changed; rescan")
                self.details[start]=row
                if action in ("network-open","network-switch"):
                    if row["format"] not in ("zstd","lz4"):
                        raise ValueError("unsupported network archive")
                    address=self.endpoint()
                    verb="archive-switch-network" if action=="network-switch" else "archive-network-open"
                    command="%s %s %s %s %s"%(verb,address,row["path"].encode("utf-8").hex(),row["format"],row["bytes"])
                    if backend_line(self.backend,command,timeout=LONG_BACKEND_TIMEOUT if action=="network-switch" else BACKEND_TIMEOUT).strip()!="OK "+row["format"]:
                        raise ValueError("network archive open failed")
                    self.record("SWITCH_OK" if action=="network-switch" else "OPEN_OK")
                    return {"format":row["format"]}
                return row
            rows=[detail(i) for i in range(start,min(start+4,len(self.entries)))]
            return {"generation":self.generation,"start":start,"total":len(self.entries),"entries":rows}
        raise ValueError("invalid network request")

def component_catalogue(root):
    """List version folders under the configured private inventory root."""
    result={"root":str(root),"state":"missing","versions":[],"activation":"unavailable"}
    if root.is_symlink():
        raise ValueError("component root must not be a symlink")
    if not root.exists():
        return result
    if not root.is_dir():
        raise ValueError("component root must be a directory")
    versions=[]
    for i,entry in enumerate(root.iterdir()):
        if i>=256:
            raise ValueError("component directory entry limit")
        if valid_component_version(entry.name) and not entry.is_symlink() and entry.is_dir():
            versions.append(entry.name)
            if len(versions)>64:
                raise ValueError("component version limit")
    result.update(state="available",versions=sorted(versions))
    return result

def valid_component_version(value):
    return (isinstance(value,str) and 1<=len(value)<=64 and value.isascii()
            and value[0].isalnum() and all(c.isalnum() or c in ".-_" for c in value))

COMPONENT_KINDS={
    "AMPR":"libSceAmpr.sprx",
    "PlayGo":"libScePlayGo.sprx",
    "AppContent":"libSceAppContent.sprx",
    "GameUpdate":"libSceGameUpdate.sprx",
    "EntitlementAccess":"libSceNpEntitlementAccess.sprx",
}

def initialize_component_directories(root):
    """Create missing private inventory directories while preserving existing contents."""
    root=root.absolute()
    if ".." in root.parts or root==Path(root.anchor):
        raise ValueError("invalid private component directory")
    chain=list(reversed(root.parents))+[root]
    targets=chain+[root/kind for kind in COMPONENT_KINDS]
    # Preflight every existing directory before creating anything. The local
    # operator must keep this private directory tree stable during setup.
    for path in targets:
        if path.is_symlink() or (path.exists() and not path.is_dir()):
            raise ValueError("component directory conflict")
    for path in targets:
        path.mkdir(mode=0o700,exist_ok=True)
        if path.is_symlink() or not path.is_dir():
            raise ValueError("component directory changed")
    return typed_component_catalogue(root)

def typed_component_catalogue(root):
    component_catalogue(root)
    return {"root":str(root),"activation":"unavailable","categories":[
        {"kind":kind,"filename":filename,**component_catalogue(root/kind)}
        for kind,filename in COMPONENT_KINDS.items()]}

def component_inspection_preferences(root):
    """Read the saved host inventory-view preferences, independently of files."""
    component_catalogue(root)
    path=root/".inspection-preferences.json"
    try:
        fd=os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK)
    except FileNotFoundError:
        return {}
    with os.fdopen(fd,"rb") as stream:
        metadata=os.fstat(stream.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink!=1 or metadata.st_size>4096:
            raise ValueError("invalid inspection preferences file")
        data=stream.read(4097)
    if len(data)>4096:
        raise ValueError("inspection preferences size")
    values=json.loads(data)
    if (not isinstance(values,dict) or any(kind not in COMPONENT_KINDS or
        not valid_component_version(version) for kind,version in values.items())):
        raise ValueError("invalid inspection preferences")
    return values

def save_component_inspection_preference(root,kind,version):
    """Save a choice for the inventory view; does not change component files."""
    if not isinstance(kind,str) or kind not in COMPONENT_KINDS or not isinstance(version,str):
        raise ValueError("invalid inspection preference")
    values=component_inspection_preferences(root)
    if version:
        if not valid_component_version(version) or version not in component_catalogue(root/kind)["versions"]:
            raise ValueError("component version unavailable")
        values[kind]=version
    else:
        values.pop(kind,None)
    if not root.is_dir():
        if not values:
            return values
        raise ValueError("component directory unavailable")
    path=root/".inspection-preferences.json"
    fd,tmp=tempfile.mkstemp(prefix=".inspection-preferences-",suffix=".pending",dir=root)
    try:
        with os.fdopen(fd,"w",encoding="utf-8") as stream:
            json.dump(values,stream,sort_keys=True)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(tmp,path)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)
    return values

def archive_preparation_status(root,line):
    """Report ordinary archive preparation and component inventory, not native execution.

    The historical backend response token 'forge-data' is kept for wire compatibility.
    It reports catalogue/member readiness, not a separate component or read policy.
    """
    row=line.strip().split()
    if (len(row)!=6 or row[:2]!=["OK","forge-data"] or row[2] not in ("0","1")
        or row[4] not in ("0","1") or any(not v.isascii() or not v.isdecimal()
        or len(v)>20 for v in (row[3],row[5]))):
        raise ValueError("invalid archive data status")
    files=integer(int(row[3]),0,2**64-1)
    member_bytes=integer(int(row[5]),0,2**64-1)
    catalogue_prepared=row[2]=="1"
    member_prepared=row[4]=="1"
    if (not catalogue_prepared and files!=0) or (not member_prepared and member_bytes!=0):
        raise ValueError("inconsistent archive data status")
    # Inventory errors must not erase the independent engine observation.
    try:
        result=typed_component_catalogue(root)
    except (ValueError,OSError) as exc:
        result={"root":str(root),"activation":"unavailable","categories":[],
                "inventory_error":str(exc)}
    result["archive"]={"catalogue_prepared":catalogue_prepared,"files":str(files),
                       "member_prepared":member_prepared,"member_bytes":str(member_bytes)}
    try:
        result["inspection_preferences"]=component_inspection_preferences(root)
    except (ValueError,OSError) as exc:
        result["inspection_preferences"]={}
        result["preferences_error"]=str(exc)
    result["native_execution"]="unverified"
    return result

# Legacy import alias; use the archive name in new callers.
forge_preparation_status=archive_preparation_status

def component_inspect(root,version,kind=None):
    if kind is not None and (not isinstance(kind,str) or kind not in COMPONENT_KINDS):
        raise ValueError("invalid component category")
    catalogue=component_catalogue(root if kind is None else root/kind)
    if not valid_component_version(version) or version not in catalogue["versions"]:
        raise ValueError("component bundle unavailable")
    binary=ROOT/"target/release/examples/component_inventory"
    if not binary.is_file():
        raise ValueError("build first: cargo build --release --example component_inventory")
    try:
        command=[str(binary),str(root),version]
        if kind is not None:
            command.append(kind)
        completed=subprocess.run(command,capture_output=True,
                                 text=True,timeout=120,check=False)
    except subprocess.TimeoutExpired as exc:
        raise ValueError("component inspection timed out") from exc
    if completed.returncode!=0 or len(completed.stdout)>16384:
        raise ValueError("component inspection failed")
    rows=completed.stdout.splitlines()
    if not rows or rows[0]!="Bundle "+version+" — inventory only" or not 1<=len(rows)-1<=32:
        raise ValueError("invalid component inventory response")
    components=[]
    for row in rows[1:]:
        fields=row.split()
        if (len(fields)!=4 or len(fields[0])!=64
            or any(c not in "0123456789abcdef" for c in fields[0])
            or not fields[2].isascii() or not fields[2].isdigit() or fields[3]!="bytes"):
            raise ValueError("invalid component inventory row")
        size=int(fields[2])
        if not 1<=size<=64*1024*1024:
            raise ValueError("component size limit")
        components.append({"name":fields[1],"sha256":fields[0],"bytes":size})
    if kind is not None and (len(components)!=1 or components[0]["name"]!=COMPONENT_KINDS[kind]):
        raise ValueError("component category mismatch")
    return {"version":version,"components":components,"activation":"unavailable"}

class Handler(BaseHTTPRequestHandler):
    def check_host(self):
        if not valid_host(self.headers.get_all("Host"),self.server.server_port):
            self.send_error(403,"Invalid Host")
            return False
        return True

    def respond(self,status,data,kind):
        self.send_response(status)
        self.send_header("Content-Type",kind)
        self.send_header("Content-Length",str(len(data)))
        self.send_header("Cache-Control","no-store")
        self.send_header("X-Content-Type-Options","nosniff")
        self.send_header("Content-Security-Policy","default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'")
        self.end_headers()
        self.wfile.write(data)

    def json(self,status,obj):
        self.respond(status,json.dumps(obj,allow_nan=False).encode(),"application/json")

    def do_GET(self):
        if not self.check_host():
            return
        assets={
            "/rc8-host-ui.js":(ROOT/"tools/rc8_host_ui.js","application/javascript; charset=utf-8"),
            "/app-icon.png":(ROOT.parent/"rc6/newui/icon0.png","image/png"),
            "/assets/monkey-mascot.webp":(ROOT.parent/"rc6/newui/monkey-mascot.webp","image/webp"),
        }
        if self.path in assets:
            path,kind=assets[self.path]
            try:
                self.respond(200,path.read_bytes(),kind)
            except OSError:
                self.send_error(404)
            return
        if self.path!="/":
            self.send_error(404)
            return
        self.respond(200,self.server.html.encode(),"text/html; charset=utf-8")

    def do_POST(self):
        if not self.check_host():
            return
        if self.path!="/api" or self.headers.get("X-Session")!=TOKEN:
            self.send_error(403)
            return
        try:
            n=int(self.headers.get("Content-Length","0"))
            if not 0<n<=1024:
                raise ValueError("request size")
            data=self.rfile.read(n)
            if len(data)!=n:
                raise ValueError("incomplete request")
            obj=parse_request(data)
            if isinstance(obj,dict) and isinstance(obj.get("action"),str) and obj["action"].startswith("network-"):
                result=self.server.network.handle(obj)
                self.json(200,{"ok":True,"result":result})
                return
            if isinstance(obj,dict) and obj.get("action")=="component-catalogue" and set(obj)=={"action"}:
                self.json(200,{"ok":True,"result":component_catalogue(self.server.component_root)})
                return
            if isinstance(obj,dict) and obj.get("action")=="component-inspect" and set(obj)=={"action","version"}:
                self.json(200,{"ok":True,"result":component_inspect(self.server.component_root,obj["version"])})
                return
            if isinstance(obj,dict) and obj.get("action")=="component-initialize" and set(obj)=={"action"}:
                self.json(200,{"ok":True,"result":initialize_component_directories(self.server.component_root)})
                return
            if isinstance(obj,dict) and obj.get("action") in ("archive-preparation-status","forge-preparation-status") and set(obj)=={"action"}:
                result=archive_preparation_status(self.server.component_root,
                    backend_line(self.server.backend,"forge-data-status"))
                self.json(200,{"ok":True,"result":result})
                return
            if isinstance(obj,dict) and obj.get("action")=="component-categories" and set(obj)=={"action"}:
                self.json(200,{"ok":True,"result":typed_component_catalogue(self.server.component_root)})
                return
            if isinstance(obj,dict) and obj.get("action")=="component-inspection-preference" and set(obj)=={"action","kind","version"}:
                result=save_component_inspection_preference(self.server.component_root,obj["kind"],obj["version"])
                self.json(200,{"ok":True,"result":result})
                return
            if isinstance(obj,dict) and obj.get("action")=="component-kind-inspect" and set(obj)=={"action","kind","version"}:
                if not isinstance(obj["kind"],str) or obj["kind"] not in COMPONENT_KINDS:
                    raise ValueError("invalid component category")
                self.json(200,{"ok":True,"result":component_inspect(self.server.component_root,obj["version"],obj["kind"])})
                return
            command=translate(obj)
            # Title pages are bounded to 16 paths plus 64 KiB of metadata each.
            action=obj["action"]
            cap=2300000 if action in ("archive-library-page","folder-page","title-icon") else (131072 if action in ("inventory-page","package-page","archive-copies") else 8192)
            raw=backend_line(self.server.backend,command,cap,
                LONG_BACKEND_TIMEOUT if action in LONG_ACTIONS else BACKEND_TIMEOUT)
            line=raw.rstrip("\r\n")
            self.json(200,{"ok":True,"result":decode_response(obj["action"],line)})
        except (ValueError,KeyError,TypeError,OSError) as exc:
            self.json(400,{"ok":False,"error":str(exc)})

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port",type=int,default=8765)
    parser.add_argument("--network-log-root",type=Path,help="Existing private directory for optional bounded network event log")
    parser.add_argument("--network-settings-root",type=Path,help="Existing private directory for network settings (default: profile or cache root)")
    parser.add_argument("--component-root",type=Path,default=Path.home()/".local/share/MonkeyMount/components",
                        help="Private read-only component inventory root (not a module loader)")
    parser.add_argument("--archive",type=Path,help="Explicit local index or directory for read-only audit")
    parser.add_argument("--settings",type=Path,help="Optional dedicated private host settings file")
    parser.add_argument("--cache",type=Path,help="Existing dedicated BananaCache directory for explicit generated-data caching")
    parser.add_argument("--map-root",type=Path,help="Existing private fixed-storage directory for immutable archive indexes")
    parser.add_argument("--profile-root",type=Path,help="Existing private single-writer directory for title profiles (default: cache directory)")
    parser.add_argument("--member",action="append",default=[],help="Explicit ordinary archive member; repeat with matching --original")
    parser.add_argument("--original",action="append",default=[],type=Path,help="Independently retained original file")
    parser.add_argument("--loose",type=Path,help="Explicit loose file for one LZ4 member comparison")
    parser.add_argument("--reference-file",type=Path,help="Independent ordinary reference file")
    parser.add_argument("--copy-file",action="append",default=[],type=Path,help="Explicit ordinary copy; up to 16")
    parser.add_argument("--volume-digest",action="append",default=[],help="Independently retained volume ID:SHA256")
    parser.add_argument("--volume-copy",action="append",default=[],help="Explicit local replica ID:path")
    parser.add_argument("--volume-network-copy",action="append",default=[],help="Explicit BNP2 replica ID:IPv4:port:relative-path")
    parser.add_argument("--library-root",action="append",default=[],type=Path,help="Local library root; repeat as needed")
    parser.add_argument("--ssd-root",action="append",default=[],type=Path,help="Library root explicitly labelled internal SSD")
    parser.add_argument("--usb-root",action="append",default=[],type=Path,help="Library root explicitly labelled USB")
    parser.add_argument("--inventory-root",type=Path,help="Explicit ordinary directory for persistent inventory")
    parser.add_argument("--inventory-dest",type=Path,help="New private metadata directory outside the source")
    args=parser.parse_args()
    if (args.inventory_root is None)!=(args.inventory_dest is None):
        parser.error("--inventory-root and --inventory-dest require each other")
    if (args.reference_file is None)!= (not args.copy_file) or len(args.copy_file)>16:
        parser.error("--reference-file and 1–16 --copy-file options require each other")
    if (len(args.member)!=len(args.original) or len(args.member)>4096
        or (args.member and args.archive is None)
        or (args.loose is not None and len(args.member)!=1)):
        parser.error("paired --member/--original require --archive; --loose requires one pair")
    binary=ROOT/"target/release/examples/local_ui_backend"
    if not binary.is_file():
        parser.error("build first: cargo build --release --example local_ui_backend")
    html=shell()
    server=HTTPServer(("127.0.0.1",args.port),Handler)
    server.component_root=args.component_root.expanduser().absolute()
    command=[str(binary)]
    for flag,roots in (("--library-root",args.library_root),("--ssd-root",args.ssd_root),("--usb-root",args.usb_root)):
        for root in roots:
            command.extend([flag,str(root.resolve(strict=True))])
    if args.inventory_root is not None:
        command.extend(["--inventory-root",str(args.inventory_root.resolve(strict=True)),"--inventory-dest",str(args.inventory_dest.absolute())])
    if args.archive is not None:
        command.extend(["--archive",str(args.archive.resolve(strict=True))])
    for name,original in zip(args.member,args.original):
        command.extend(["--member",name,"--original",str(original.resolve(strict=True))])
    if args.loose is not None:
        command.extend(["--loose",str(args.loose.resolve(strict=True))])
    if args.reference_file is not None:
        reference=args.reference_file.resolve(strict=True)
        copies=[p.resolve(strict=True) for p in args.copy_file]
        if reference in copies or len(set(copies))!=len(copies):
            parser.error("reference and copy paths must be distinct")
        command.extend(["--reference-file",str(reference)])
        for p in copies:
            command.extend(["--copy-file",str(p)])
    for value in args.volume_digest:
        command.extend(["--volume-digest",value])
    for value in args.volume_copy:
        command.extend(["--volume-copy",value])
    for value in args.volume_network_copy:
        command.extend(["--volume-network-copy",value])
    if args.settings is not None:
        command.extend(["--settings",str(args.settings.absolute())])
    if args.cache is not None:
        command.extend(["--cache",str(args.cache.absolute())])
    if args.map_root is not None:
        command.extend(["--map-root",str(args.map_root.resolve(strict=True))])
    if args.profile_root is not None:
        command.extend(["--profile-root",str(args.profile_root.resolve(strict=True))])
    network_root=args.network_settings_root or args.profile_root or args.cache
    if network_root is not None:
        if network_root.is_symlink() or not network_root.is_dir():parser.error("network settings root must be a private existing directory")
        network_root=network_root.resolve(strict=True)
        sources=[*args.library_root,*args.ssd_root,*args.usb_root,*args.copy_file,*args.original]
        if args.archive is not None:sources.append(args.archive if args.archive.is_dir() else args.archive.parent)
        if args.inventory_root is not None:sources.append(args.inventory_root)
        if args.reference_file is not None:sources.append(args.reference_file)
        if args.loose is not None:sources.append(args.loose)
        for source in sources:
            source=source.resolve(strict=True)
            if network_root==source or network_root in source.parents or source in network_root.parents:
                parser.error("network settings root must be separate from source trees")
    backend=subprocess.Popen(command,stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True,bufsize=1)
    try:
        if backend_line(backend,timeout=BACKEND_TIMEOUT).strip()!="OK ready":
            raise RuntimeError("Rust backend failed to initialize")
        server.backend=backend
        server.network=NetworkLibrary(backend,args.network_log_root.resolve(strict=True) if args.network_log_root is not None else None,network_root)
        server.html=html
        print(f"Open http://127.0.0.1:{server.server_port}/ in your browser",flush=True)
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        if backend.poll() is None:
            try:
                backend.stdin.write("quit\n")
                backend.stdin.flush()
                backend.wait(timeout=5)
            except (OSError,ValueError,subprocess.TimeoutExpired):
                stop_backend(backend)

if __name__=="__main__":
    main()
