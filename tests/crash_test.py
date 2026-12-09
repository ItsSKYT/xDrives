"""Nagle zakonczenie programu zaraz po zapisie: wszystko ma trafic na serwer.

Uzycie: python crash_test.py <mount_local> <katalog roboczy>
"""
import os, subprocess, sys, time

exe, work = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
src = os.path.join(work, "crash")
os.makedirs(src, exist_ok=True)
old = os.urandom(400_000)
with open(os.path.join(src, "stary.bin"), "wb") as f:
    f.write(old)


def start():
    log = open(os.path.join(work, "crash.log"), "w+b")
    p = subprocess.Popen([exe, src, "X", "0", "120"], stdout=log, stderr=log)
    for _ in range(300):
        time.sleep(0.2)
        with open(log.name, encoding="utf-8", errors="replace") as f:
            for line in f:
                if line.startswith("zamontowano "):
                    d = line[len("zamontowano "):].rsplit(" w ", 1)[0]
                    return p, d + "\\" if d.endswith(":") else d
        if p.poll() is not None:
            break
    sys.exit("dysk sie nie zamontowal: " + open(log.name, encoding="utf-8", errors="replace").read())


want = {"zamkniety.bin": os.urandom(3_000_000), "fsync.bin": os.urandom(100_000), "stary.bin": os.urandom(250_000)}
want.update({f"maly{i}.txt": os.urandom(500 + i) for i in range(30)})
p, d = start()
for name, data in want.items():
    f = open(os.path.join(d, name), "wb")
    f.write(data)
    if name == "fsync.bin":
        f.flush()
        os.fsync(f.fileno())
    f.close()
p.kill()
p.wait()
sent = sum(os.path.exists(os.path.join(src, n)) for n in want)
print(f"w chwili awarii na serwerze bylo {sent} z {len(want)} plikow", flush=True)
time.sleep(1)
p, d = start()
bad = list(want)
for _ in range(60):
    time.sleep(0.5)
    bad = []
    for name, data in want.items():
        try:
            with open(os.path.join(src, name), "rb") as f:
                got = f.read()
        except OSError:
            got = None
        if got != data:
            bad.append((name, None if got is None else len(got), len(data)))
    if not bad:
        break
p.kill()
p.wait()
print("BLAD awaria: " + str(bad) if bad else "OK   awaria: wszystkie pliki na serwerze")
sys.exit(bool(bad))
