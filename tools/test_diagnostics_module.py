#!/usr/bin/env python3
"""Independent collector ABI/bounds test. No native console claims."""
import ctypes as c
import _ctypes
from pathlib import Path

class Observation(c.Structure):
    _fields_=[("revision",c.c_uint8*32),("generation",c.c_uint64),
              ("ordinal",c.c_uint32),("stage",c.c_uint32),
              ("bytes",c.c_uint64),("elapsed_us",c.c_uint64)]
class Totals(c.Structure):
    _fields_=[(k,c.c_uint64) for k in ("samples","bytes","elapsed_us")]
class Block(c.Structure):
    _fields_=[("ordinal",c.c_uint32),("reserved",c.c_uint32),
              ("local",Totals),("lan",Totals)]
class Report(c.Structure):
    _fields_=[("revision",c.c_uint8*32),("generation",c.c_uint64),
              ("stages",Totals*9),("slow",Block*16),("dropped_slow",c.c_uint64)]

def main():
    path=str(Path(__file__).resolve().parents[1]/"target/release/monkey-diagnostics.so")
    maps=Path("/proc/self/maps")
    assert path not in maps.read_text()
    m=c.CDLL(path)
    assert path in maps.read_text()
    m.monkey_diag_create.restype=c.c_void_p
    m.monkey_diag_abi.restype=c.c_uint32
    m.monkey_diag_bytes.restype=c.c_size_t
    m.monkey_diag_record.argtypes=[c.c_void_p,c.POINTER(Observation)]
    m.monkey_diag_reports.argtypes=[c.c_void_p,c.POINTER(Report),c.c_size_t]
    m.monkey_diag_reports.restype=c.c_size_t
    for name in ("monkey_diag_destroy","monkey_diag_reset"):
        fn=getattr(m,name);fn.argtypes=[c.c_void_p];fn.restype=None
    m.monkey_diag_record.restype=None
    state=m.monkey_diag_create()
    out=(Report*8)()
    assert state
    try:
        assert m.monkey_diag_abi()==1
        assert c.sizeof(Observation)==64 and c.sizeof(Report)==1160
        assert m.monkey_diag_bytes()==9296
        assert m.monkey_diag_reports(state,out,8)==0
        o=Observation()
        o.generation=1;o.stage=1;o.bytes=4096;o.elapsed_us=30000
        for n in range(17):
            o.ordinal=n;m.monkey_diag_record(state,c.byref(o))
        assert m.monkey_diag_reports(state,out,8)==1
        assert out[0].stages[1].samples==17 and out[0].dropped_slow==1
        assert out[0].slow[0].lan.samples==1 and out[0].slow[0].local.samples==0
        o.revision[0]=1
        m.monkey_diag_record(state,c.byref(o))
        assert m.monkey_diag_reports(state,out,8)==2
        assert {r.revision[0] for r in out[:2]}=={0,1}
        for n in range(2,11):
            o.generation=n;m.monkey_diag_record(state,c.byref(o))
        assert m.monkey_diag_reports(state,out,8)==8
        assert {r.generation for r in out}==set(range(3,11))
        m.monkey_diag_reset(state)
        assert m.monkey_diag_reports(state,out,8)==0
    finally:
        m.monkey_diag_destroy(state)
        _ctypes.dlclose(m._handle)
    assert path not in maps.read_text()
    print("C diagnostics ABI, allocation, bounded reports, revision separation, reset and unload: PASS")

if __name__=="__main__":
    main()
