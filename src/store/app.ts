import type { AppSettings, ConnectionConfig, DriveSnapshot, DriverStatusInfo, View } from "../types";
import { en, pl, type Dict } from "../i18n/index";
import * as api from "../api/tauri";

export class Store {
  drives: DriveSnapshot[] = [];
  settings: AppSettings | null = null;
  driver: DriverStatusInfo | null = null;
  view: View = "dashboard";
  editing: ConnectionConfig | null = null;
  locale: "en" | "pl" = "en";
  toast: string | null = null;
  busy = new Set<string>();
  private listeners = new Set<() => void>();

  dict(): Dict {
    return this.locale === "pl" ? pl : en;
  }

  t(key: keyof Dict): string {
    return this.dict()[key];
  }

  subscribe(fn: () => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  private emit() {
    for (const fn of this.listeners) fn();
  }

  setView(view: View) {
    this.view = view;
    this.editing = null;
    this.emit();
  }

  async editDrive(id: string) {
    this.editing = await api.getConnection(id);
    this.view = "add";
    this.emit();
  }

  showToast(msg: string) {
    this.toast = msg;
    this.emit();
    window.setTimeout(() => {
      this.toast = null;
      this.emit();
    }, 3200);
  }

  async boot() {
    try {
      const [drives, settings, driver, lang] = await Promise.all([
        api.listDrives(),
        api.getSettings(),
        api.driverStatus(),
        api.detectedLanguage(),
      ]);
      this.drives = drives;
      this.settings = settings;
      this.driver = driver;
      this.locale = lang.startsWith("pl") ? "pl" : "en";
      if (settings.language.startsWith("pl")) this.locale = "pl";
      else if (settings.language === "en") this.locale = "en";
    } catch {
      this.settings = {
        language: "auto",
        start_minimized: false,
        autostart_app: false,
        notify_on_error: true,
        notify_on_mount: false,
        default_cache_size_mb: 512,
        default_chunk_size: 262144,
        keepalive_secs: 30,
        reconnect_max_backoff_secs: 60,
        theme: "dark",
      };
      this.locale = navigator.language.toLowerCase().startsWith("pl") ? "pl" : "en";
    }
    this.emit();
    try {
      await api.onDrivesChanged((d) => {
        this.drives = d;
        this.emitDrives();
      });
    } catch {
      /* no event bus outside the desktop shell */
    }
    window.setInterval(async () => {
      try {
        this.drives = await api.listDrives();
        this.emitDrives();
      } catch {
        /* ignore polling errors while backend is busy */
      }
    }, 1500);
  }

  private emitDrives() {
    if (this.view === "dashboard") this.emit();
  }

  async withBusy(id: string, fn: () => Promise<void>) {
    this.busy.add(id);
    this.emit();
    try {
      await fn();
    } finally {
      this.busy.delete(id);
      this.emit();
    }
  }
}

export const store = new Store();
