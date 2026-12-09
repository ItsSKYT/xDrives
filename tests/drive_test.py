"""Test poprawnosci i wydajnosci zamontowanego dysku.

Uzycie: python drive_test.py X: [katalog_na_serwerze]   (poza Windows zamiast X: katalog dysku)
Jesli podano katalog na serwerze, po tescie sprawdzane jest, ze dane tam dotarly.
"""
import ctypes, hashlib, mmap, os, random, shutil, subprocess, sys, tempfile, threading, time, unicodedata

WIN = os.name == "nt"
MAC = sys.platform == "darwin"
root = sys.argv[1].rstrip("\\/") + os.sep
server = sys.argv[2] if len(sys.argv) > 2 else None
base = os.path.join(root, "xd_test")
fails = []


def step(name, when=True):
    def deco(f):
        if not when:
            return f
        t = time.perf_counter()
        try:
            r = f()
            print(f"OK   {name:44} {time.perf_counter() - t:7.2f} s  {r or ''}", flush=True)
        except Exception as e:  # noqa: BLE001
            fails.append(name)
            print(f"BLAD {name:44} {time.perf_counter() - t:7.2f} s  {type(e).__name__}: {e}", flush=True)
        return f
    return deco


def sha(p):
    return hashlib.file_digest(open(p, "rb"), "sha256").hexdigest()


def j(*a):
    return os.path.join(base, *a)


shutil.rmtree(base, ignore_errors=True)
os.makedirs(base)
tmp = tempfile.mkdtemp()
big = os.path.join(tmp, "big.bin")
MB = 1 << 20
with open(big, "wb") as f:
    for _ in range(200):
        f.write(os.urandom(MB))
want = sha(big)


@step("zapis sekwencyjny 200 MB")
def _():
    t = time.perf_counter()
    shutil.copyfile(big, j("big.bin"))
    return f"{200 / (time.perf_counter() - t):.0f} MB/s"


@step("suma kontrolna po zapisie")
def _():
    assert sha(j("big.bin")) == want


@step("500 malych plikow: zapis")
def _():
    os.mkdir(j("many"))
    for i in range(500):
        with open(j("many", f"f{i}.txt"), "w") as f:
            f.write(f"plik {i} " * 50)


@step("500 malych plikow: lista i odczyt")
def _():
    assert len(os.listdir(j("many"))) == 500
    for i in range(500):
        assert open(j("many", f"f{i}.txt")).read() == f"plik {i} " * 50


@step("500 malych plikow: kasowanie")
def _():
    shutil.rmtree(j("many"))
    assert not os.path.exists(j("many"))


@step("losowe zapisy, obcinanie i odczyty (wzorzec)")
def _():
    rnd = random.Random(7)
    ref = bytearray()
    p = j("rand.bin")
    open(p, "wb").close()
    for rnd_no in range(6):
        with open(p, "r+b") as f:
            for _ in range(150):
                op = rnd.random()
                if op < 0.55:
                    off = rnd.randrange(0, len(ref) + 5000)
                    d = rnd.randbytes(rnd.randrange(1, 40000))
                    f.seek(off)
                    f.write(d)
                    if len(ref) < off:
                        ref.extend(b"\0" * (off - len(ref)))
                    ref[off:off + len(d)] = d
                elif op < 0.65:
                    f.flush()
                    n = rnd.randrange(0, len(ref) + 1000)
                    f.truncate(n)
                    if n < len(ref):
                        del ref[n:]
                    else:
                        ref.extend(b"\0" * (n - len(ref)))
                else:
                    off = rnd.randrange(0, len(ref) + 1)
                    n = rnd.randrange(0, 50000)
                    f.seek(off)
                    assert f.read(n) == bytes(ref[off:off + n]), "rozne dane"
        assert open(p, "rb").read() == bytes(ref), f"runda {rnd_no}"
        time.sleep(0.4)


@step("zmiana nazwy pliku i katalogu")
def _():
    os.makedirs(j("a", "b"))
    open(j("a", "b", "x.txt"), "w").write("x")
    os.rename(j("a", "b", "x.txt"), j("a", "b", "y.txt"))
    os.rename(j("a"), j("c"))
    assert open(j("c", "b", "y.txt")).read() == "x"
    assert not os.path.exists(j("a"))
    os.rename(j("c"), j("C"))
    assert "C" in os.listdir(base)


@step("zapis w stylu Office (tmp + podmiana)")
def _():
    p = j("dok.docx")
    open(p, "w").write("v0")
    for i in range(10):
        t = j(f"~tmp{i}.tmp")
        open(t, "w").write(f"v{i + 1}")
        os.rename(p, j("dok.bak"))
        os.rename(t, p)
        os.remove(j("dok.bak"))
        assert open(p).read() == f"v{i + 1}"
    open(j("repl.tmp"), "w").write("nowe")
    os.replace(j("repl.tmp"), p)
    assert open(p).read() == "nowe"


@step("nazwy z polskimi znakami i wielkosc liter")
def _():
    open(j("Zażółć gęślą jaźń.txt"), "w").write("ok")
    if sys.platform == "linux":
        # Tu wielkosc liter ma znaczenie: to dwa rozne pliki.
        open(j("zażółć GĘŚLĄ jaźń.TXT"), "w").write("inny")
        assert open(j("Zażółć gęślą jaźń.txt")).read() == "ok"
        os.remove(j("zażółć GĘŚLĄ jaźń.TXT"))
        open(j("dwu:kropek?.txt"), "w").write("znaki")
        assert "dwu:kropek?.txt" in os.listdir(base)
    else:
        assert open(j("zażółć GĘŚLĄ jaźń.TXT")).read() == "ok"
    # macOS podaje nazwy w rozkładzie NFD (UTF-8-MAC), a literały w teście są w NFC.
    assert any(unicodedata.normalize("NFC", n) == unicodedata.normalize("NFC", "Zażółć gęślą jaźń.txt")
               for n in os.listdir(base))


@step("macOS: metadane bez plikow ._ (ADS)", MAC)
def _():
    p = j("ads.bin")
    open(p, "wb").write(b"x")
    r = subprocess.run(["xattr", "-w", "com.apple.FinderInfo", "0" * 32, p], capture_output=True, text=True)
    assert r.returncode == 0, r.stderr[:300]
    time.sleep(0.5)
    junk = [n for n in os.listdir(base) if n.startswith("._")]
    assert not junk, junk


@step("bledy: brak pliku, kolizja, niepusty katalog")
def _():
    for f, e in [(lambda: open(j("brak")), FileNotFoundError), (lambda: os.mkdir(j("C")), FileExistsError),
                 (lambda: os.rmdir(j("C")), OSError), (lambda: open(j("brak", "x"), "w"), FileNotFoundError)]:
        try:
            f()
        except e:
            continue
        raise AssertionError(f"brak {e}")


@step("wylacznosc dostepu (sharing violation)", WIN)
def _():
    k = ctypes.WinDLL("kernel32", use_last_error=True)
    k.CreateFileW.restype = ctypes.c_void_p
    p = j("excl.txt")
    open(p, "w").write("1")
    h = k.CreateFileW(p, 0x80000000 | 0x40000000, 0, None, 3, 0, None)
    assert h != ctypes.c_void_p(-1).value
    try:
        open(p).read()
        raise AssertionError("otwarto mimo wylacznosci")
    except PermissionError:
        pass
    finally:
        k.CloseHandle(ctypes.c_void_p(h))
    assert open(p).read() == "1"


@step("blokady zakresow (LockFile)", WIN)
def _():
    import msvcrt
    p = j("lock.bin")
    open(p, "wb").write(b"0" * 100)
    with open(p, "r+b") as a, open(p, "r+b") as b:
        msvcrt.locking(a.fileno(), msvcrt.LK_NBLCK, 10)
        try:
            msvcrt.locking(b.fileno(), msvcrt.LK_NBLCK, 10)
            raise AssertionError("podwojna blokada")
        except OSError:
            pass
        a.seek(0)
        msvcrt.locking(a.fileno(), msvcrt.LK_UNLCK, 10)
        msvcrt.locking(b.fileno(), msvcrt.LK_NBLCK, 10)


# macOS smbfs nie przekazuje flock do serwera SMB (blokady są lokalne), więc ten
# mechanizm sprawdzamy tylko na Linuxie, gdzie dysk jest montowany przez FUSE.
@step("blokady pliku (flock)", not WIN and not MAC)
def _():
    import fcntl
    with open(j("lock.bin"), "wb") as a, open(j("lock.bin"), "rb") as b:
        fcntl.flock(a, fcntl.LOCK_EX)
        try:
            fcntl.flock(b, fcntl.LOCK_EX | fcntl.LOCK_NB)
            raise AssertionError("podwojna blokada")
        except BlockingIOError:
            pass
        fcntl.flock(a, fcntl.LOCK_UN)


@step("kasowanie otwartego pliku", not WIN)
def _():
    p = j("otwarty.txt")
    with open(p, "w+b") as f:
        f.write(b"abc")
        f.flush()
        os.remove(p)
        assert not os.path.exists(p)
        f.seek(0)
        assert f.read() == b"abc"
        open(p, "w").write("nowy")
    assert open(p).read() == "nowy"
    os.remove(p)
    assert "otwarty.txt" not in os.listdir(base)


@step("mapowanie pliku w pamieci (mmap)")
def _():
    p = j("map.bin")
    open(p, "wb").write(b"\0" * 300000)
    with open(p, "r+b") as f, mmap.mmap(f.fileno(), 0) as m:
        m[100000:100005] = b"hello"
        m.flush()
    assert open(p, "rb").read()[100000:100005] == b"hello"


@step("SQLite: 200 transakcji")
def _():
    import sqlite3
    c = sqlite3.connect(j("db.sqlite"))
    c.execute("create table t(i int)")
    for i in range(200):
        with c:
            c.execute("insert into t values(?)", (i,))
    assert c.execute("select count(*) , sum(i) from t").fetchone() == (200, 19900)
    c.close()
    c = sqlite3.connect(j("db.sqlite"))
    assert c.execute("pragma integrity_check").fetchone() == ("ok",)
    c.close()


@step("8 watkow naraz: zapis, odczyt, sumy")
def _():
    err = []

    def w(n):
        try:
            for i in range(8):
                d = os.urandom(random.randrange(1, 3 * MB))
                p = j(f"t{n}_{i}.bin")
                open(p, "wb").write(d)
                assert open(p, "rb").read() == d, p
                os.remove(p)
        except Exception as e:  # noqa: BLE001
            err.append(e)
    ts = [threading.Thread(target=w, args=(n,)) for n in range(8)]
    [t.start() for t in ts]
    [t.join() for t in ts]
    assert not err, err[:2]


@step("powiadomienia o zmianach", WIN)
def _():
    k = ctypes.windll.kernel32
    k.CreateFileW.restype = ctypes.c_void_p
    h = k.CreateFileW(base, 1, 7, None, 3, 0x02000000, None)
    buf = ctypes.create_string_buffer(4096)
    n = ctypes.c_ulong()
    got = []

    def wait():
        if k.ReadDirectoryChangesW(ctypes.c_void_p(h), buf, 4096, False, 0x1FF, ctypes.byref(n), None, None):
            got.append(n.value)
    t = threading.Thread(target=wait, daemon=True)
    t.start()
    time.sleep(0.5)
    open(j("zmiana.txt"), "w").write("!")
    t.join(5)
    assert got and got[0] > 0, "brak powiadomienia"
    k.CloseHandle(ctypes.c_void_p(h))


@step("czas modyfikacji po kopiowaniu")
def _():
    s = os.path.join(tmp, "m.txt")
    open(s, "w").write("czas")
    os.utime(s, (1600000000, 1600000000))
    shutil.copy2(s, j("m.txt"))
    time.sleep(2.5)
    m = os.stat(j("m.txt")).st_mtime
    assert abs(m - 1600000000) < 3, m


@step("git init + commit na dysku")
def _():
    d = j("repo")
    os.mkdir(d)

    def g(*a):
        r = subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.com",
                            *a], cwd=d, capture_output=True, text=True)
        assert r.returncode == 0, r.stderr[:300]
        return r.stdout
    g("init", "-q")
    for i in range(20):
        open(os.path.join(d, f"{i}.txt"), "w").write(str(i))
    g("add", ".")
    g("commit", "-qm", "x")
    assert g("status", "--porcelain") == ""


@step("uruchomienie exe z dysku", WIN)
def _():
    shutil.copyfile(r"C:\Windows\System32\where.exe", j("w.exe"))
    r = subprocess.run([j("w.exe"), "cmd"], capture_output=True, text=True)
    assert "cmd.exe" in r.stdout, r


@step("500 losowych odczytow 4 KB")
def _():
    t = time.perf_counter()
    with open(j("big.bin"), "rb", buffering=0) as f, open(big, "rb", buffering=0) as g:
        for _ in range(500):
            o = random.randrange(0, 199 * MB)
            f.seek(o)
            g.seek(o)
            assert f.read(4096) == g.read(4096)
    return f"{500 / (time.perf_counter() - t):.0f}/s"


if server:
    @step("dane dotarly na serwer")
    def _():
        end = time.time() + 60
        while time.time() < end:
            try:
                if sha(os.path.join(server, "xd_test", "big.bin")) == want and \
                        sha(os.path.join(server, "xd_test", "rand.bin")) == sha(j("rand.bin")) and \
                        sha(os.path.join(server, "xd_test", "db.sqlite")) == sha(j("db.sqlite")):
                    return
            except OSError:
                pass
            time.sleep(0.5)
        raise AssertionError("tresc na serwerze sie rozni")

shutil.rmtree(tmp, ignore_errors=True)
print("\nWSZYSTKO OK" if not fails else f"\nBLEDY: {fails}")
sys.exit(bool(fails))
