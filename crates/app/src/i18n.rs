//! Polski i angielski.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static EN: AtomicBool = AtomicBool::new(false);

pub fn set(lang: &str) {
    let en = match lang {
        "pl" => false,
        "en" => true,
        _ => !crate::sys::polish(),
    };
    EN.store(en, Relaxed);
    gpui_component::set_locale("en");
}
pub fn en() -> bool {
    EN.load(Relaxed)
}
pub fn t(pl: &'static str, en: &'static str) -> &'static str {
    if self::en() { en } else { pl }
}

/// Komunikaty rdzenia są po polsku; tu ich angielskie wersje (od najdłuższych).
const ERRORS: &[(&str, &str)] = &[
    ("ten Windows nie obsługuje własnego portu SMB (potrzebny Windows 11 24H2 lub nowszy)", "this Windows does not support custom SMB ports (Windows 11 24H2 or newer is required)"),
    ("nie można odszyfrować konfiguracji (utworzona na innym komputerze lub koncie)", "cannot decrypt the settings (created on another computer or account)"),
    ("usługa nie wydała tokenu odświeżania; zaloguj się jeszcze raz", "the service did not issue a refresh token; sign in again"),
    ("plik zmienił się na serwerze, nie można połączyć zmian", "the file changed on the server; changes cannot be merged"),
    ("istnieje już połączenie z tym serwerem na innym koncie", "there is already a connection to this server with another account"),
    ("brak programu fusermount3 (zainstaluj pakiet fuse3)", "fusermount3 is missing (install the fuse3 package)"),
    ("udział SMB na Linuksie podłącz w menedżerze plików", "connect SMB shares in your file manager on Linux"),
    ("system nie podał miejsca dysku", "the system did not report where the drive is"),
    ("system nie zamontował dysku", "the system did not mount the drive"),
    ("plik usunięto z serwera przed pobraniem całości", "the file was deleted on the server before it was fully downloaded"),
    ("plik na serwerze jest krótszy niż na liście", "the file on the server is shorter than listed"),
    ("dokument Google edytuje się w przeglądarce", "Google documents are edited in the browser"),
    ("serwer nie odpowiada przy logowaniu", "the server does not respond during sign-in"),
    ("serwer nie obsługuje szyfrowania TLS", "the server does not support TLS"),
    ("niezrozumiała odpowiedź serwera SFTP", "unexpected SFTP server response"),
    ("serwer odrzucił klucze z agenta", "the server rejected the agent's keys"),
    ("błędna nazwa użytkownika lub hasło", "wrong username or password"),
    ("ten adres nie jest serwerem WebDAV", "this address is not a WebDAV server"),
    ("zegar komputera jest źle ustawiony", "the computer clock is set incorrectly"),
    ("połączenie z serwerem przerwane", "the server connection was lost"),
    ("nie znaleziono serwera lub udziału", "server or share not found"),
    ("Windows odrzucił logowanie do dysku", "Windows rejected the drive sign-in"),
    ("Windows nie zamontował dysku", "Windows did not mount the drive"),
    ("nieznany format pliku konfiguracji", "unknown settings file format"),
    ("podaj identyfikator klienta (client ID)", "enter the client ID"),
    ("nie ma takiego wiadra (bucket)", "no such bucket"),
    ("podaj nazwę wiadra (bucket)", "enter the bucket name"),
    ("certyfikat serwera nie jest zaufany", "the server certificate is not trusted"),
    ("certyfikat lub szyfrowanie", "certificate or encryption"),
    ("serwer nie ma włączonego SFTP", "SFTP is not enabled on the server"),
    ("serwer nie podał listy katalogu", "the server did not list the directory"),
    ("serwer zapisał niepełny plik", "the server stored an incomplete file"),
    ("plik zmienia się w trakcie odczytu", "the file is changing while being read"),
    ("plik skrócono w trakcie wysyłki", "the file was truncated during upload"),
    ("plik zmienił się na serwerze", "the file changed on the server"),
    ("plik jest wciąż zapisywany", "the file is still being written"),
    ("nieoczekiwana odpowiedź serwera", "unexpected server response"),
    ("niezrozumiała odpowiedź", "unexpected response from"),
    ("klucz serwera zmienił się z", "the server key changed from"),
    ("nie podał adresu wysyłki", "did not return an upload URL"),
    ("nie rozpoczął wysyłki", "did not start the upload"),
    ("serwer zamknął połączenie", "the server closed the connection"),
    ("serwer zamknął sesję SFTP", "the server closed the SFTP session"),
    ("serwer przestał odpowiadać", "the server stopped responding"),
    ("to nie jest serwer FTP", "this is not an FTP server"),
    ("uszkodzone dane logowania", "damaged sign-in data"),
    ("niedozwolony znak w nazwie", "invalid character in the name"),
    ("serwer prosi o przerwę", "the server asks to slow down"),
    ("błędne dane od serwera", "invalid data from the server"),
    ("tryb pasywny nie działa", "passive mode does not work"),
    ("brak wolnych liter dysków", "no free drive letters"),
    ("nieznany klucz serwera", "unknown server key"),
    ("serwer odrzucił klucz", "the server rejected the key"),
    ("podaj hasło albo klucz", "enter a password or a key"),
    ("dysk tylko do odczytu", "the drive is read-only"),
    ("upłynął czas logowania", "sign-in timed out"),
    ("zaloguj się ponownie", "sign in again"),
    ("agent SSH nie działa", "the SSH agent is not running"),
    ("serwer odmówił połączenia", "the server refused the connection"),
    ("serwer nie odpowiada", "the server does not respond"),
    ("pobieranie przerwane", "download interrupted"),
    ("katalog nie jest pusty", "the directory is not empty"),
    ("ścieżka nie istnieje", "path does not exist"),
    ("to nie jest katalog", "not a directory"),
    ("to jest katalog", "is a directory"),
    ("logowanie nieudane", "sign-in failed"),
    ("jest już zajęta", "is already in use"),
    ("klucz prywatny", "private key"),
    ("brak nazwy komputera", "missing computer name"),
    ("lista katalogu", "directory listing"),
    ("przekroczono czas", "timed out"),
    ("wysyłka stanęła", "upload stalled"),
    ("nie znaleziono", "not found"),
    ("dysk odłączony", "drive disconnected"),
    ("odmowa dostępu", "access denied"),
    ("nieobsługiwane", "not supported"),
    ("brak miejsca", "no space left"),
    ("już istnieje", "already exists"),
    ("błąd serwera", "server error"),
    ("odpowiedź", "response"),
    ("pobieranie", "download"),
    ("rozłączono", "disconnected"),
    ("połączenie", "connection"),
    ("logowanie", "sign-in"),
    ("wysyłka", "upload"),
    ("usunięto", "deleted"),
    ("odmowa", "refused"),
    ("adres", "address"),
    ("litera", "letter"),
    ("brak", "missing"),
    (" na ", " to "),
    ("(kod ", "(code "),
];
pub fn err(e: &str) -> String {
    let mut s = e.to_string();
    if en() {
        for (a, b) in ERRORS {
            if s.contains(a) {
                s = s.replace(a, b);
            }
        }
    }
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}
