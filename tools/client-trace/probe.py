# Attaches to the running client and prints frida's view of the main module. Changes nothing.
import sys, frida
session = frida.attach("BlightedNewWorld.exe")
script = session.create_script("""
const m = Process.mainModule;
send({name: m.name, base: m.base.toString(), size: m.size, arch: Process.arch,
      fn_236c0: m.base.add(0x2a236c0).toString(),
      bytes: hexdump(m.base.add(0x2a236c0), {length: 32, header: false, ansi: false})});
""")
script.on("message", lambda m, d: print(m.get("payload", m)))
script.load()
session.detach()
print("frida", frida.__version__)
