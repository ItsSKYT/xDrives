<p align="center"><img src="docs/banner-pl.png" alt="xDrives: zdalne pliki jak zwykłe dyski" width="100%"></p>

<p align="center"><a href="README.md">English</a> · <b>Polski</b></p>

<p align="center">
  <a href="https://github.com/ItsSKYT/xDrives/releases/latest"><img src="https://img.shields.io/github/v/release/ItsSKYT/xDrives?style=flat-square&label=wersja&color=white&labelColor=262626" alt="wersja"></a>
  <a href="https://github.com/ItsSKYT/xDrives/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/ItsSKYT/xDrives/ci.yml?branch=main&style=flat-square&label=testy&labelColor=262626" alt="testy"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/licencja-MIT-white?style=flat-square&labelColor=262626" alt="licencja: MIT"></a>
</p>

xDrives podłącza serwery i chmury jako zwykłe dyski: litery w Windows, wolumeny w Finderze, katalogi w Linuksie. To jeden natywny program, bez instalowania sterowników i bez WebView.

**Obsługuje** SFTP, WebDAV (w tym Nextcloud), FTP, FTPS, S3 (też MinIO i R2), SMB, Google Drive, OneDrive i Dropbox.

## Pobieranie

Pobierz [najnowsze wydanie](https://github.com/ItsSKYT/xDrives/releases/latest):

| System | Plik | Gdzie są dyski | Wymagania |
|---|---|---|---|
| **Windows** | `windows-x64.exe` | `S:`, `T:`… | Windows 11 24H2 lub nowszy |
| **macOS**, Apple Silicon | `macos-arm64.dmg` | `/Volumes/<nazwa>` | macOS 12 lub nowszy |
| **macOS**, Intel | `macos-x64.dmg` | `/Volumes/<nazwa>` | macOS 12 lub nowszy |
| **Linux**, x64 lub ARM | `.deb` albo `.tar.gz` | `~/xDrives/<nazwa>` | `fuse3`; Ubuntu 22.04, Debian 12 lub nowsze |

<details>
<summary><b>Pierwsze uruchomienie: system może poprosić o zgodę</b></summary>

<br>Program nie jest podpisany.

- **Windows:** w oknie SmartScreen wybierz **Więcej informacji**, potem **Uruchom mimo to**. Niczego nie trzeba instalować.
- **macOS:** przeciągnij xDrives do Programów i otwórz. Potem zezwól na niego w **Ustawieniach systemowych → Prywatność i ochrona**.
  Przez [Homebrew](https://brew.sh): `brew install --cask itsskyt/tap/xdrives`

</details>

<p align="center"><img src="docs/screens-pl.png" alt="Lista dysków, dodawanie dysku i ustawienia" width="100%"></p>

## Co potrafi

- **Zapis nie czeka na sieć.** Pliki trafiają najpierw na Twój dysk i wysyłają się w tle. Po awarii lub zerwaniu połączenia wysyłka rusza dalej.
- **Szybki odczyt.** Dane pobierają się z wyprzedzeniem i zostają w pamięci podręcznej o rozmiarze, który ustawisz.
- **Nic nie nadpisze się po cichu.** Gdy plik zmienił się w dwóch miejscach naraz, zostają obie wersje.
- **SSH jednym kliknięciem.** Terminal na serwerze SFTP otworzysz z programu, a w Windows także z menu pod prawym przyciskiem w Eksploratorze.
- **Bezpieczne hasła.** Są w Menedżerze poświadczeń Windows, pęku kluczy macOS albo Secret Service w Linuksie (gdy go nie ma, w zaszyfrowanym pliku).
- **Jasny i ciemny, po polsku i angielsku.** xDrives dopasowuje się do systemu.

## Na co uważać

- **Chmury** (Google Drive, OneDrive, Dropbox) wymagają własnego identyfikatora aplikacji (client ID). Formularz podpowiada, gdzie go utworzyć.
- **macOS:** tagi, etykiety i rozszerzone atrybuty Findera nie zapisują się na serwerach i znikają bez ostrzeżenia. Treść plików jest bezpieczna.
- **Dowiązania do katalogów** na serwerze działają jak zwykłe katalogi: usunięcie ich zawartości usuwa oryginalne pliki.
- **Udziały SMB** podłącza sam system, więc omijają pamięć podręczną xDrives. W Linuksie nie są dostępne.
- **GNOME** pokaże ikonę w zasobniku dopiero z rozszerzeniem AppIndicator. Bez niego okno otworzysz, uruchamiając xDrives ponownie.

## Jak działa

W Windows i macOS program uruchamia mały serwer SMB 3.1.1, dostępny tylko z Twojego komputera i chroniony losowym hasłem. Klient sieciowy wbudowany w system podłącza go jako dysk. W Linuksie dyski działają przez FUSE.

## Budowanie

Potrzebny jest Rust 1.100, `rustup` pobierze go sam.

| System | Dodatkowo | Polecenie | Wynik |
|---|---|---|---|
| Windows | Visual Studio Build Tools | `cargo build --release -p xdrives` | `target\release\xdrives.exe` |
| macOS | Xcode | `./macos.sh` | `target/xDrives.app` |
| Linux | pakiety poniżej | `cargo build --release -p xdrives` | `target/release/xdrives` |

```sh
sudo apt install clang pkg-config fuse3 libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libfontconfig-dev
```

`crates/core` to protokoły, pamięć podręczna i serwer SMB, a `crates/app` to okno zrobione w GPUI. Zmienna `XDRIVES_DATA` przenosi dane programu w inne miejsce, np. na czas testów.

## Licencja

[MIT](LICENSE)
