# Dumps memory around an address as rows of 0x80 bytes: floats and u16 values. Read only.
import sys, frida
addr, before, count = int(sys.argv[1], 16), int(sys.argv[2], 16), int(sys.argv[3])
s = frida.attach("BlightedNewWorld.exe")
sc = s.create_script("""
rpc.exports = { read(a, n) { try { return Array.from(new Uint8Array(ptr(a).readByteArray(n))); } catch (e) { return null; } } };
""")
sc.load()
import struct
data = sc.exports_sync.read(hex(addr - before), before + count * 0x80)
s.detach()
if data is None:
    sys.exit("unreadable")
b = bytes(data)
for row in range(0, len(b), 0x80):
    chunk = b[row:row + 0x80]
    fl = struct.unpack("<32f", chunk)
    u16 = struct.unpack("<64H", chunk)
    print(hex(addr - before + row))
    print("  f32:", " ".join(f"{v:.3f}" if abs(v) < 1e6 and v == v else "-" for v in fl))
    print("  u16:", " ".join(str(v) for v in u16[:32]))
