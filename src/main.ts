import "./styles.css";
import { store } from "./store/app";
import * as api from "./api/tauri";
import type {
  ConnectionExtra,
  DriveSnapshot,
  DriveStatus,
  NewConnectionRequest,
  Protocol,
  SecretBundle,
} from "./types";
import type { Dict } from "./i18n/index";

const SERVERS: Protocol[] = ["sftp", "webdav", "ftp", "ftps", "smb"];
const CLOUDS: Protocol[] = ["google_drive", "onedrive", "dropbox", "s3"];

const PROTOCOL_LABEL: Record<Protocol, keyof Dict> = {
  sftp: "protocolSftp",
  webdav: "protocolWebdav",
  ftp: "protocolFtp",
  ftps: "protocolFtps",
  smb: "protocolSmb",
  google_drive: "protocolGdrive",
  onedrive: "protocolOnedrive",
  dropbox: "protocolDropbox",
  s3: "protocolS3",
};

function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text) node.textContent = text;
  return node;
}

function formatBytes(n: number): string {
  if (!Number.isFinite(n) || n < 0) return "—";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let v = n;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i += 1;
  }
  return `${v.toFixed(v >= 10 || i === 0 ? 0 : 1)} ${units[i]}`;
}

function formatRate(n: number): string {
  if (!n) return "0 B/s";
  return `${formatBytes(n)}/s`;
}

function statusColor(s: DriveStatus): string {
  switch (s) {
    case "connected":
      return "text-ok";
    case "connecting":
      return "text-warn";
    case "error":
      return "text-bad";
    default:
      return "text-muted";
  }
}

function statusLabel(s: DriveStatus, t: Dict): string {
  switch (s) {
    case "connected":
      return t.connected;
    case "connecting":
      return t.connecting;
    case "error":
      return t.error;
    default:
      return t.disconnected;
  }
}

function mountGlyph(point: string): string {
  if (/^[a-zA-Z]:/.test(point)) return point.slice(0, 2).toUpperCase();
  const leaf = point.replace(/\\/g, "/").split("/").filter(Boolean).pop();
  return (leaf ?? "MNT").slice(0, 3).toUpperCase();
}

function renderSidebar(root: HTMLElement) {
  const t = store.dict();
  const aside = el("aside", "h-full w-56 shrink-0 border-r border-line bg-panel flex flex-col");
  const brand = el("div", "px-5 pt-6 pb-5");
  brand.append(
    el("div", "text-[14px] font-medium tracking-tight", t.appName),
    el("div", "text-[11px] text-muted mt-0.5", t.tagline),
  );

  const nav = el("nav", "px-3 flex flex-col gap-0.5");
  const items: Array<[typeof store.view, string]> = [
    ["dashboard", t.navDashboard],
    ["add", t.navAdd],
    ["settings", t.navSettings],
  ];
  for (const [id, label] of items) {
    const b = el(
      "button",
      `text-left px-3 py-2 rounded-md text-[13px] transition ${
        store.view === id ? "bg-raised text-ink" : "text-muted hover:text-ink hover:bg-raised/70"
      }`,
      label,
    );
    b.addEventListener("click", () => store.setView(id));
    nav.append(b);
  }

  const foot = el("div", "mt-auto p-4 text-[11px] text-muted leading-relaxed", t.noTelemetry);
  aside.append(brand, nav, foot);
  root.append(aside);
}

function renderDriveCard(drive: DriveSnapshot): HTMLElement {
  const t = store.dict();
  const card = el(
    "article",
    "rounded-xl border border-line bg-panel p-5 flex flex-col gap-4",
  );
  const top = el("div", "flex items-start justify-between gap-3");
  const letter = el(
    "div",
    "drive-letter h-12 w-12 rounded-lg bg-canvas border border-line grid place-items-center font-mono text-lg text-ink",
    mountGlyph(drive.mount_point),
  );
  const meta = el("div", "min-w-0 flex-1");
  meta.append(
    el("h2", "text-[14px] font-medium truncate", drive.name),
    el("p", "text-xs text-muted mt-1 truncate", `${store.t(PROTOCOL_LABEL[drive.protocol])} · ${drive.endpoint}`),
  );
  const st = el("div", `flex items-center gap-2 text-xs ${statusColor(drive.status)}`);
  const dot = el("span", `status-dot h-1.5 w-1.5 rounded-sm bg-current ${drive.status === "connected" || drive.status === "connecting" ? "pulse-live" : ""}`);
  st.append(dot, el("span", "", statusLabel(drive.status, t)));
  top.append(letter, meta, st);

  const stats = el("div", "grid grid-cols-3 gap-3 text-xs");
  const usedPct = drive.total_bytes ? Math.min(100, Math.round((drive.used_bytes / drive.total_bytes) * 100)) : 0;
  const sizeText = drive.total_bytes
    ? `${formatBytes(drive.used_bytes)} / ${formatBytes(drive.total_bytes)}`
    : "—";
  stats.append(
    kv(t.letter, drive.mount_point),
    kv(t.used, drive.total_bytes ? `${usedPct}% · ${sizeText}` : "—"),
    kv(t.io, `↓ ${formatRate(drive.bytes_in_per_sec)}  ↑ ${formatRate(drive.bytes_out_per_sec)}`),
  );
  if (drive.total_bytes) {
    const bar = el("div", "h-1 rounded-full bg-canvas border border-line overflow-hidden");
    const fill = el("div", "h-full bg-ink");
    fill.style.width = `${usedPct}%`;
    bar.append(fill);
    stats.append(bar);
    bar.className = "h-1 rounded-full bg-canvas border border-line overflow-hidden col-span-3";
  }

  if (drive.error) {
    card.append(el("p", "text-xs text-bad bg-raised border border-line rounded-md px-3 py-2", drive.error));
  }

  const actions = el("div", "flex flex-wrap gap-2");
  const busy = store.busy.has(drive.id);
  if (drive.status === "connected") {
    actions.append(
      btn(t.unmount, async () => {
        await store.withBusy(drive.id, async () => {
          await api.unmountDrive(drive.id);
          store.drives = await api.listDrives();
        });
      }, busy, false),
      btn(t.open, async () => api.openMount(drive.mount_point), busy, true),
    );
  } else {
    actions.append(
      btn(t.mount, async () => {
        await store.withBusy(drive.id, async () => {
          try {
            await api.mountDrive(drive.id);
          } catch (e) {
            store.showToast(String(e));
          }
          store.drives = await api.listDrives();
        });
      }, busy, false),
    );
  }
  if (drive.protocol === "sftp") {
    actions.append(
      btn(t.ssh, async () => {
        try {
          await api.openSsh(drive.id);
        } catch (e) {
          store.showToast(String(e));
        }
      }, busy, true),
    );
  }
  actions.append(
    btn(t.edit, async () => {
      try {
        await store.editDrive(drive.id);
      } catch (e) {
        store.showToast(String(e));
      }
    }, busy, true),
    btn(t.remove, async () => {
      if (!confirm(t.confirmDelete)) return;
      await api.deleteConnection(drive.id);
      store.drives = await api.listDrives();
    }, busy, true),
  );

  card.append(top, stats, actions);
  return card;
}

function kv(k: string, v: string): HTMLElement {
  const wrap = el("div", "rounded-md bg-canvas border border-line px-3 py-2");
  wrap.append(el("div", "text-[10px] uppercase tracking-wider text-muted", k), el("div", "mt-1 text-ink font-mono text-[12px] truncate", v));
  return wrap;
}

function btn(label: string, onClick: () => void, disabled = false, ghost = false): HTMLButtonElement {
  const b = el(
    "button",
    `px-3 py-1.5 rounded-md text-xs font-medium transition ${
      ghost
        ? "border border-line text-ink hover:bg-raised"
        : "bg-ink text-canvas hover:bg-ink/90"
    } disabled:opacity-40`,
    label,
  ) as HTMLButtonElement;
  b.type = "button";
  b.disabled = disabled;
  b.addEventListener("click", (e) => {
    e.preventDefault();
    onClick();
  });
  return b;
}

function renderDashboard(main: HTMLElement) {
  main.replaceChildren();
  const t = store.dict();
  const head = el("div", "flex items-end justify-between mb-6");
  head.append(
    el("h1", "text-xl font-medium tracking-tight", t.navDashboard),
    btn(t.navAdd, () => store.setView("add")),
  );
  main.append(head);
  if (!store.drives.length) {
    const empty = el("div", "rounded-xl border border-line p-16 text-center bg-panel");
    empty.append(
      el("div", "mx-auto mb-4 h-11 w-11 rounded-md border border-line grid place-items-center font-mono text-muted", "—"),
      el("h2", "text-base font-medium", t.emptyTitle),
      el("p", "text-sm text-muted mt-2 max-w-md mx-auto", t.emptyBody),
    );
    const cta = btn(t.emptyCta, () => store.setView("add"));
    cta.className += " mt-6";
    empty.append(cta);
    main.append(empty);
    return;
  }
  const grid = el("div", "grid gap-4 md:grid-cols-2");
  for (const d of store.drives) grid.append(renderDriveCard(d));
  main.append(grid);
}

function field(label: string, inputEl: HTMLElement): HTMLElement {
  const wrap = el("div", "block");
  const lab = el("label", "block text-xs text-muted mb-1.5", label);
  const id = inputEl.id || `f-${label}`;
  if (!inputEl.id) inputEl.id = id;
  lab.setAttribute("for", inputEl.id);
  wrap.append(lab, inputEl);
  return wrap;
}

function input(type: string, value = "", placeholder = ""): HTMLInputElement {
  const i = el(
    "input",
    "w-full rounded-md bg-canvas border border-line px-3 py-2 text-sm outline-none focus:border-ink",
  ) as HTMLInputElement;
  i.type = type;
  i.value = value;
  i.placeholder = placeholder;
  i.autocomplete = "off";
  i.spellcheck = false;
  i.setAttribute("autocorrect", "off");
  i.setAttribute("autocapitalize", "none");
  i.addEventListener("keydown", (e) => {
    if (e.key === "Enter") e.preventDefault();
  });
  return i;
}

function checkbox(label: string, checked = false): { wrap: HTMLElement; box: HTMLInputElement } {
  const wrap = el("label", "flex items-center gap-2 text-sm text-ink");
  const box = el("input", "accent-ink") as HTMLInputElement;
  box.type = "checkbox";
  box.checked = checked;
  wrap.append(box, el("span", "", label));
  return { wrap, box };
}

function uniqueDriveName(base: string): string {
  const taken = new Set(store.drives.map((d) => d.name.trim().toLowerCase()));
  if (!taken.has(base.toLowerCase())) return base;
  for (let i = 2; i < 10_000; i += 1) {
    const candidate = `${base} ${i}`;
    if (!taken.has(candidate.toLowerCase())) return candidate;
  }
  return `${base} ${Date.now()}`;
}

function protocolCaption(p: Protocol): string {
  const n = store.drives.filter((d) => d.protocol === p).length;
  const label = store.t(PROTOCOL_LABEL[p]);
  return n ? `${label} (${n})` : label;
}

function renderAdd(main: HTMLElement) {
  main.replaceChildren();
  const t = store.dict();
  const editing = store.editing;
  main.append(el("h1", "text-xl font-medium tracking-tight", editing ? t.editTitle : t.wizardTitle));
  if (!editing) {
    main.append(el("p", "text-sm text-muted mt-1 mb-6", t.wizardHint));
  }

  const protoWrap = el("div", "space-y-5");
  let protocol: Protocol = editing?.protocol ?? "sftp";

  const pick = (title: string, list: Protocol[]) => {
    const block = el("div");
    block.append(el("h2", "text-xs uppercase tracking-wider text-muted mb-2", title));
    const row = el("div", "flex flex-wrap gap-2");
    for (const p of list) {
      const b = el(
        "button",
        "proto-btn px-3 py-2 rounded-md border border-line text-sm text-muted hover:text-ink hover:bg-raised",
        protocolCaption(p),
      ) as HTMLButtonElement;
      b.type = "button";
      b.dataset.protocol = p;
      b.disabled = Boolean(editing);
      if (editing) b.classList.add("opacity-50");
      b.addEventListener("click", (e) => {
        e.preventDefault();
        if (editing) return;
        protocol = p;
        refreshProto();
        paintForm();
      });
      row.append(b);
    }
    block.append(row);
    return block;
  };

  protoWrap.append(pick(t.servers, SERVERS), pick(t.clouds, CLOUDS));
  main.append(protoWrap);

  const formHost = el("div", "mt-8 max-w-3xl");
  main.append(formHost);

  const refreshProto = () => {
    protoWrap.querySelectorAll<HTMLButtonElement>(".proto-btn").forEach((b) => {
      const p = b.dataset.protocol as Protocol;
      const active = p === protocol;
      b.textContent = protocolCaption(p);
      b.classList.toggle("border-ink", active);
      b.classList.toggle("bg-raised", active);
      b.classList.toggle("text-ink", active);
    });
  };

  const paintForm = () => {
    formHost.replaceChildren();
    const cloud = CLOUDS.includes(protocol);
    const extra = editing?.extra ?? {};
    const name = input("text", editing?.name ?? uniqueDriveName(store.t(PROTOCOL_LABEL[protocol])));
    const host = input("text", editing?.host ?? "", "example.com");
    host.id = "conn-host";
    const port = input("number", String(editing?.port ?? defaultPort(protocol)));
    const user = input("text", editing?.username ?? "");
    const pass = input("password");
    const remote = input("text", editing?.remote_path ?? "/");
    const mount = input("text", editing?.mount_point ?? "");
    let mountTouched = Boolean(editing?.mount_point);
    mount.addEventListener("input", () => {
      mountTouched = true;
    });
    if (!editing) {
      void api.defaultMount(name.value).then((v) => {
        if (!mountTouched && !mount.value) mount.value = v;
      }).catch(() => {});
      name.addEventListener("change", async () => {
        if (!mountTouched) mount.value = await api.defaultMount(name.value || "drive");
      });
    }

    const share = input("text", extra.smb_share ?? "");
    const domain = input("text", extra.smb_domain ?? "");
    const keyPath = input("text", extra.private_key_path ?? "");
    const keyPass = input("password");
    const https = checkbox(t.https, extra.webdav_https !== false);
    const bucket = input("text", extra.bucket ?? "");
    const region = input("text", extra.region ?? "auto");
    const endpoint = input("text", extra.endpoint ?? "", "https://s3.amazonaws.com");
    const access = input("text", extra.access_key_id ?? "");
    const secret = input("password");
    const pathStyle = checkbox(t.pathStyle, extra.path_style !== false);
    const clientId = input("text", extra.oauth_client_id ?? "");
    const clientSecret = input("password");
    const tenant = input("text", extra.oauth_tenant ?? "common");
    const ro = checkbox(t.readonly, editing?.readonly ?? false);
    const auto = checkbox(t.autostart, editing?.autostart ?? true);

    const grid = el("div", "grid md:grid-cols-2 gap-4");
    grid.append(field(t.name, name));
    if (!cloud || protocol === "s3") {
      grid.append(field(t.host, host), field(t.port, port));
    }
    if (protocol === "sftp" || protocol === "ftp" || protocol === "ftps" || protocol === "webdav" || protocol === "smb") {
      grid.append(field(t.username, user), field(editing ? t.passwordKeep : t.password, pass));
    }
    if (protocol === "sftp") grid.append(field(t.privateKey, keyPath), field(t.passphrase, keyPass));
    if (protocol === "webdav") grid.append(https.wrap);
    if (protocol === "smb") grid.append(field(t.share, share), field(t.domain, domain));
    if (protocol === "s3") {
      grid.append(
        field(t.bucket, bucket),
        field(t.region, region),
        field(t.endpoint, endpoint),
        field(t.accessKey, access),
        field(t.secretKey, secret),
        pathStyle.wrap,
      );
    }
    if (cloud && protocol !== "s3") {
      grid.append(field(t.oauthClientId, clientId), field(t.oauthSecret, clientSecret));
      if (protocol === "onedrive") grid.append(field(t.tenant, tenant));
    }
    grid.append(field(t.remotePath, remote), field(t.mountPoint, mount), ro.wrap, auto.wrap);
    formHost.append(grid);

    const status = el("p", "text-sm text-muted mt-4 min-h-5");
    const actions = el("div", "flex gap-2 mt-6");
    const collect = (secrets?: SecretBundle): NewConnectionRequest => {
      const extra: ConnectionExtra = {
        use_agent: false,
        known_hosts_strict: false,
        webdav_https: https.box.checked,
        private_key_path: keyPath.value || null,
        smb_share: share.value || null,
        smb_domain: domain.value || null,
        bucket: bucket.value || null,
        region: region.value || null,
        endpoint: endpoint.value || null,
        path_style: pathStyle.box.checked,
        access_key_id: access.value || null,
        oauth_client_id: clientId.value || null,
        oauth_client_secret: clientSecret.value || null,
        oauth_tenant: tenant.value || null,
      };
      return {
        name: name.value.trim() || store.t(PROTOCOL_LABEL[protocol]),
        protocol,
        host: host.value || null,
        port: port.value ? Number(port.value) : null,
        username: user.value || null,
        remote_path: remote.value || "/",
        mount_point: mount.value || null,
        readonly: ro.box.checked,
        autostart: auto.box.checked,
        extra,
        secrets: secrets ?? {
          password: pass.value || null,
          passphrase: keyPass.value || null,
          secret_key: secret.value || null,
        },
      };
    };

    let oauthSecrets: SecretBundle | null = null;
    if (cloud && protocol !== "s3") {
      actions.append(
        btn(t.authorize, async () => {
          status.textContent = "…";
          try {
            oauthSecrets = await api.oauthConnectNew(protocol, collect().extra ?? {});
            status.textContent = t.connected;
            status.className = "text-sm text-ok mt-4";
          } catch (e) {
            status.textContent = String(e);
            status.className = "text-sm text-bad mt-4";
          }
        }, false, true),
      );
    }
    actions.append(
      btn(t.test, async () => {
        status.textContent = t.testing;
        status.className = "text-sm text-muted mt-4";
        try {
          const res = await api.testConnection(collect(oauthSecrets ?? undefined));
          status.textContent = res.ok
            ? `${res.message} (${res.latency_ms} ms)${res.listing.length ? " · " + res.listing.slice(0, 6).join(", ") : ""}`
            : res.message;
          status.className = `text-sm mt-4 ${res.ok ? "text-ok" : "text-bad"}`;
        } catch (e) {
          status.textContent = String(e);
          status.className = "text-sm text-bad mt-4";
        }
      }, false, true),
      btn(t.save, async () => {
        status.textContent = t.saving;
        try {
          const body = collect(oauthSecrets ?? undefined);
          if (editing) {
            await api.updateConnection({
              id: editing.id,
              name: body.name,
              host: body.host,
              port: body.port,
              username: body.username,
              remote_path: body.remote_path,
              mount_point: body.mount_point,
              readonly: body.readonly,
              autostart: body.autostart,
              extra: body.extra,
              secrets: body.secrets,
            });
            store.drives = await api.listDrives();
            store.setView("dashboard");
          } else {
            await api.addConnection(body);
            store.drives = await api.listDrives();
            store.showToast(t.savedAddAnother);
            refreshProto();
            paintForm();
          }
        } catch (e) {
          status.textContent = String(e);
          status.className = "text-sm text-bad mt-4";
        }
      }),
      btn(t.cancel, () => store.setView("dashboard"), false, true),
    );
    formHost.append(status, actions);
  };

  refreshProto();
  paintForm();
}

function defaultPort(p: Protocol): number {
  switch (p) {
    case "sftp":
      return 22;
    case "ftp":
    case "ftps":
      return 21;
    case "smb":
      return 445;
    default:
      return 443;
  }
}

function renderSettings(main: HTMLElement) {
  main.replaceChildren();
  const t = store.dict();
  const s = store.settings;
  if (!s) return;
  main.append(el("h1", "text-xl font-medium tracking-tight mb-6", t.settingsTitle));

  const lang = el("select", "w-full rounded-md bg-canvas border border-line px-3 py-2 text-sm outline-none focus:border-ink") as HTMLSelectElement;
  for (const [val, label] of [
    ["auto", t.languageAuto],
    ["en", t.languageEn],
    ["pl", t.languagePl],
  ] as const) {
    const o = el("option", "", label) as HTMLOptionElement;
    o.value = val;
    if (s.language === val) o.selected = true;
    lang.append(o);
  }

  const cache = input("number", String(s.default_cache_size_mb));
  const keep = input("number", String(s.keepalive_secs));
  const min = checkbox(t.startMinimized, s.start_minimized);
  const auto = checkbox(t.autostartApp, s.autostart_app);
  const nErr = checkbox(t.notifyError, s.notify_on_error);
  const nMount = checkbox(t.notifyMount, s.notify_on_mount);

  const grid = el("div", "grid md:grid-cols-2 gap-4 max-w-3xl");
  grid.append(field(t.language, lang), field(t.cacheSize, cache), field(t.keepalive, keep), min.wrap, auto.wrap, nErr.wrap, nMount.wrap);
  main.append(grid);

  const drv = store.driver;
  if (drv) {
    const box = el("div", "mt-8 max-w-3xl rounded-xl border border-line bg-panel p-5");
    box.append(
      el("h2", "text-sm font-medium mb-2", t.driver),
      el("p", `text-sm ${drv.available ? "text-ok" : "text-warn"}`, `${drv.kind} · ${drv.available ? t.driverOk : t.driverMissing}${drv.version ? " · " + drv.version : ""}`),
      el("p", "text-xs text-muted mt-2", drv.install_hint),
    );
    if (!drv.available && drv.install_url) {
      const a = el("a", "inline-block mt-3 text-xs text-ink underline", t.installDriver) as HTMLAnchorElement;
      a.href = drv.install_url;
      a.target = "_blank";
      box.append(a);
    }
    main.append(box);
  }

  const status = el("p", "text-sm mt-4");
  main.append(
    btn(t.saveSettings, async () => {
      const next = {
        ...s,
        language: lang.value,
        start_minimized: min.box.checked,
        autostart_app: auto.box.checked,
        notify_on_error: nErr.box.checked,
        notify_on_mount: nMount.box.checked,
        default_cache_size_mb: Number(cache.value) || 512,
        keepalive_secs: Number(keep.value) || 30,
      };
      store.settings = await api.saveSettings(next);
      try {
        await api.setAppAutostart(next.autostart_app);
      } catch {
        /* autostart plugin may be unavailable in dev */
      }
      store.locale = next.language.startsWith("pl") ? "pl" : next.language === "auto" ? store.locale : "en";
      if (next.language === "auto") {
        const detected = await api.detectedLanguage();
        store.locale = detected.startsWith("pl") ? "pl" : "en";
      }
      status.textContent = t.save;
      status.className = "text-sm text-ok mt-4";
      paintedView = null;
      render();
    }),
    status,
  );
}

type Shell = {
  sidebarHost: HTMLElement;
  main: HTMLElement;
  toastHost: HTMLElement;
};

let shell: Shell | null = null;
let paintedView: (typeof store.view) | null = null;
let paintedLocale: string | null = null;

function render() {
  const app = document.getElementById("app");
  if (!app) return;

  if (!shell) {
    app.replaceChildren();
    const wrap = el("div", "h-svh w-full flex overflow-hidden bg-canvas text-ink");
    const sidebarHost = el("div", "h-full self-stretch shrink-0 flex");
    const main = el("main", "flex-1 min-h-0 p-8 overflow-auto");
    const toastHost = el("div");
    wrap.append(sidebarHost, main);
    app.append(wrap, toastHost);
    shell = { sidebarHost, main, toastHost };
  }

  const navChanged = paintedView !== store.view || paintedLocale !== store.locale;
  if (navChanged) {
    shell.sidebarHost.replaceChildren();
    renderSidebar(shell.sidebarHost);
    if (store.view === "dashboard") renderDashboard(shell.main);
    else if (store.view === "add") renderAdd(shell.main);
    else renderSettings(shell.main);
    paintedView = store.view;
    paintedLocale = store.locale;
  } else if (store.view === "dashboard") {
    renderDashboard(shell.main);
  }

  shell.toastHost.replaceChildren();
  if (store.toast) {
    const toast = el(
      "div",
      "fixed bottom-6 right-6 rounded-lg bg-panel border border-line px-4 py-3 text-sm",
      store.toast,
    );
    shell.toastHost.append(toast);
  }
}

store.subscribe(render);

store
  .boot()
  .then(render)
  .catch((err) => {
    const app = document.getElementById("app");
    if (app) app.textContent = String(err);
  });
