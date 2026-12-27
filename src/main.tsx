import { Library } from "./Library";
import { AudioSettings } from "./AudioSettings";
import { ReadinessCard } from "./ReadinessCard";
import { useEffect, useState, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import {
  Timer,
  Monitor,
  SlidersHorizontal,
  Clapperboard,
  AudioLines,
  Settings,
  History,
  FolderOpen,
  Check,
  Keyboard,
  RefreshCw,
  Camera,
} from "lucide-react";
import logo from "../src-tauri/icons/128.png";
import "@fontsource-variable/vazirmatn";
import "./style.css";
import { EstimateCard } from "./EstimateCard";
import type { Config, Estimate, Display, Status } from "./model";

const tabs = [
  "الالتقاط والحفظ",
  "مكتبة المقاطع",
  "الصوت والمسارات",
  "الإعدادات",
];
const icons = [History, Clapperboard, AudioLines, Settings];
function Choice<T extends string | number | null>({
  label,
  values,
  value,
  onChange,
  labels,
}: {
  label: string;
  values: T[];
  value: T;
  onChange: (v: T) => void;
  labels?: string[];
}) {
  return (
    <fieldset>
      <legend>{label}</legend>
      <div className="choices">
        {values.map((x, i) => (
          <button
            key={String(x)}
            aria-pressed={value === x}
            onClick={() => onChange(x)}
          >
            {labels?.[i] ?? x}
          </button>
        ))}
      </div>
    </fieldset>
  );
}
function Toggle({
  children,
  value,
  onChange,
}: {
  children: ReactNode;
  value: boolean;
  onChange: (v: boolean) => void;
}) {
  return (
    <button
      className="toggle"
      role="switch"
      aria-checked={value}
      onClick={() => onChange(!value)}
    >
      {children}
      <i />
    </button>
  );
}
function Pill({ status }: { status: Status }) {
  return (
    <span className={"pill " + status.kind}>
      <i />
      {status.label || "جارٍ فحص الجهاز…"}
    </span>
  );
}
function App() {
  const [tab, setTab] = useState(0);
  const [config, setConfig] = useState<Config>();
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const [screens, setScreens] = useState<Display[]>([]);
  const [status, setStatus] = useState<Status>({
    kind: "idle",
    label: "جارٍ فحص الجهاز…",
  });
  const game = status.game;
  const [estimate, setEstimate] = useState<Estimate>();
  const [duration, setDuration] = useState("");
  const [binding, setBinding] = useState<null | "clip" | "screenshot">(null);
  const [shotNote, setShotNote] = useState("");
  const [shotting, setShotting] = useState(false);
  function refresh() {
    invoke<Display[]>("monitors")
      .then(setScreens)
      .catch(() => setScreens([]));
  }
  useEffect(() => {
    invoke<Config>("load_config")
      .then((c) => {
        setConfig(c);
        setDuration(String(c.custom_minutes));
      })
      .catch((e) => setError(String(e)));
    refresh();
    window.addEventListener("focus", refresh);
    const sub = listen<Status>("game", (e) => setStatus(e.payload));
    const subShot = listen<{ file_name: string; copied: boolean }>(
      "screenshot-taken",
      (e) => {
        if (e.payload?.file_name) {
          setShotNote(
            `تم حفظ لقطة الشاشة: ${e.payload.file_name}` +
              (e.payload.copied ? " · نُسخت للحافظة (Ctrl+V)" : ""),
          );
        }
      },
    );
    void sub.then(() => invoke<Status>("active")).then(setStatus);
    return () => {
      window.removeEventListener("focus", refresh);
      void sub.then((f) => f());
      void subShot.then((f) => f());
    };
  }, []);
  useEffect(() => {
    void invoke("hotkeys_suspend", { paused: binding !== null }).catch(
      () => {},
    );
    return () => {
      if (binding !== null) {
        void invoke("hotkeys_suspend", { paused: false }).catch(() => {});
      }
    };
  }, [binding]);
  useEffect(() => {
    if (!config) return;
    let current = true;
    invoke<Estimate>("estimate", {
      config: { ...config, maxwell: status.gpu?.profile !== "Turing+" },
    })
      .then((s) => {
        if (current) setEstimate(s);
      })
      .catch((e) => setError(String(e)));
    return () => {
      current = false;
    };
  }, [config, status.gpu?.profile]);
  if (!config) return <main>{error || "جارٍ تحميل الإعدادات…"}</main>;
  const c = config;
  function update(changes: Partial<Config>) {
    const next = { ...c, ...changes };
    setConfig(next);
    setSaving(true);
    setError("");
    invoke("save_config", { config: next })
      .then(() => {
        setSaving(false);
      })
      .catch((e) => {
        setSaving(false);
        setConfig(c);
        setError(String(e));
      });
  }
  const selected = screens.find((s) => s.id === c.monitor);
  const target =
    c.monitor === "auto"
      ? screens.find((s) => s.device === game?.device)
      : selected;
  return (
    <div className="shell">
      <aside>
        <div className="brand" dir="ltr">
          <img src={logo} width="46" alt="" />
          VRM
        </div>
        <nav>
          {tabs.map((label, i) => {
            const Icon = icons[i];
            return (
              <button
                key={label}
                className={tab === i ? "selected" : ""}
                onClick={() => {
                  setTab(i);
                  setBinding(null);
                }}
              >
                <Icon />
                {label}
              </button>
            );
          })}
        </nav>
        <footer>
          <Keyboard />
          اختصار الحفظ<kbd dir="ltr">{c.hotkey}</kbd>
        </footer>
      </aside>
      <main>
        <header>
          <h1>{tabs[tab]}</h1>
          <Pill status={status} />
        </header>
        {tab === 0 && (
          <section className="engine panel">
            <div>
              <bdi dir="ltr">
                {status.gpu?.name}{" "}
                {status.gpu?.mib
                  ? " · " + (status.gpu.mib / 1024).toFixed(1) + " GB"
                  : ""}
              </bdi>
              <p>
                <bdi dir="ltr">
                  {status.gpu?.profile} {status.source}
                </bdi>{" "}
                · {status.mode}
              </p>
            </div>
            <div className="flex items-center gap-2 flex-wrap">
              <button
                className="engine-secondary"
                disabled={shotting}
                onClick={() => {
                  setShotting(true);
                  setShotNote("");
                  void invoke<{ file_name: string; copied: boolean }>(
                    "take_screenshot",
                  )
                    .catch((e) => setError(String(e)))
                    .finally(() => setShotting(false));
                }}
              >
                <Camera size={17} />
                لقطة شاشة الآن
              </button>
              <button
                disabled={!status.ready || status.saving}
                onClick={() => void invoke("save_clip")}
              >
                <Clapperboard size={18} />
                حفظ اللقطة الآن
              </button>
            </div>
          </section>
        )}
        {(status.message || shotNote) && tab !== 1 && (
          <p role="status" className="mb-4 break-all">
            {shotNote || status.message}
          </p>
        )}
        {error && (
          <div role="alert">
            تعذّر حفظ الإعدادات. {error}{" "}
            <button onClick={() => update({})}>إعادة المحاولة</button>
          </div>
        )}
        {tab === 0 && (
          <div className="layout">
            <div className="grid gap-4">
              <section className="panel">
                <h2>
                  <Monitor />
                  مصدر الالتقاط
                  <button
                    className="ms-auto"
                    title="تحديث الشاشات"
                    onClick={refresh}
                  >
                    <RefreshCw size={16} />
                  </button>
                </h2>
                <select
                  aria-label="الشاشة"
                  value={c.monitor}
                  onChange={(e) => update({ monitor: e.target.value })}
                >
                  <option value="auto">تلقائي — اتبع شاشة اللعبة النشطة</option>
                  {!selected && c.monitor !== "auto" && (
                    <option value={c.monitor}>الشاشة المحددة غير متصلة</option>
                  )}
                  {screens.map((s, i) => (
                    <option key={s.id} value={s.id}>
                      {i + 1} · ⁦{s.name} — {s.width} × {s.height} ·{" "}
                      {s.hz.toFixed(2)} Hz⁩ {s.primary ? "(الرئيسية)" : ""}
                    </option>
                  ))}
                </select>
                {!screens.length && <p>تعذّر العثور على شاشات متصلة.</p>}
                {game && (
                  <p>
                    اللعبة النشطة: {game.name} · {target?.name}
                  </p>
                )}
                <Toggle
                  value={c.start_desktop_capture}
                  onChange={(v) => update({ start_desktop_capture: v })}
                >
                  بدء التقاط سطح المكتب
                </Toggle>
              </section>
              <section className="panel">
                <h2>
                  <Timer />
                  مدة اللقطة <small>بالدقائق</small>
                </h2>
                <Choice
                  label=""
                  values={[1, 2, 3, 5, null]}
                  labels={["1", "2", "3", "5", "مخصّصة"]}
                  value={c.preset}
                  onChange={(preset) => {
                    setDuration(String(c.custom_minutes));
                    update({ preset });
                  }}
                />
                {c.preset === null && (
                  <label className="flex items-center gap-4 mt-3">
                    من نصف دقيقة إلى 30 دقيقة
                    <input
                      type="number"
                      dir="ltr"
                      min=".5"
                      max="30"
                      step="any"
                      value={duration}
                      onChange={(e) => {
                        setDuration(e.target.value);
                        if (e.target.value && e.target.validity.valid)
                          update({ custom_minutes: Number(e.target.value) });
                      }}
                      onBlur={() => setDuration(String(c.custom_minutes))}
                    />
                  </label>
                )}
              </section>
              <section className="panel grid gap-4">
                <h2>
                  <SlidersHorizontal />
                  إعدادات الفيديو
                </h2>
                <div className="grid grid-cols-[3fr_2fr] gap-4">
                  <Choice
                    label="الدقة"
                    values={["720p", "1080p", "1440p"]}
                    value={c.resolution}
                    onChange={(resolution) => update({ resolution })}
                  />
                  <Choice
                    label="الإطارات في الثانية"
                    values={[30, 60]}
                    value={c.fps}
                    onChange={(fps) => update({ fps })}
                  />
                </div>
                <Choice
                  label="الجودة"
                  values={["Medium", "High", "Very High", "Ultra"]}
                  labels={["متوسطة", "عالية", "عالية جدًا", "فائقة"]}
                  value={c.quality}
                  onChange={(quality) => update({ quality })}
                />
                <label>
                  ترميز الفيديو
                  <select
                    value={c.codec}
                    onChange={(e) => update({ codec: e.target.value })}
                  >
                    <option value="HEVC">HEVC — موصى به لمساحة أصغر</option>
                    <option value="H.264">H.264 — توافق شامل</option>
                  </select>
                </label>
                <div className="grid grid-cols-2 gap-4">
                  <Choice
                    label="صيغة الملف"
                    values={["MP4", "MKV"]}
                    value={c.container}
                    onChange={(container) => update({ container })}
                  />
                </div>
              </section>
            </div>
            <EstimateCard c={c} value={estimate} />
          </div>
        )}
        {tab === 1 && <Library />}
        {tab === 2 && <AudioSettings c={c} update={update} />}
        {tab === 3 && (
          <div className="grid gap-4">
            <section className="panel grid gap-5">
              <h2>
                <FolderOpen />
                مجلد الحفظ
              </h2>
              <button
                className="field"
                onClick={async () => {
                  const path = await open({ directory: true });
                  if (path) update({ storage_folder: path });
                }}
              >
                <bdi dir="ltr">{c.storage_folder}</bdi>تغيير
              </button>
              <Toggle
                value={c.auto_start_windows}
                onChange={(v) => update({ auto_start_windows: v })}
              >
                تشغيل VRM في الخلفية عند بدء تشغيل Windows
              </Toggle>
              <hr />
              <h2>
                <Keyboard />
                اختصار حفظ اللقطة
              </h2>
              <button
                className="field"
                onClick={() => setBinding("clip")}
                onBlur={() => setBinding((b) => (b === "clip" ? null : b))}
                onKeyDown={(e) => {
                  if (binding !== "clip") return;
                  e.preventDefault();
                  if (e.key === "Escape") {
                    setBinding(null);
                    return;
                  }
                  if (
                    !/^(Key[A-Z]|Digit\d|Numpad\d|F\d{1,2}|PrintScreen)$/.test(
                      e.code,
                    )
                  )
                    return;
                  const hotkey = [
                    e.ctrlKey && "Ctrl",
                    e.altKey && "Alt",
                    e.shiftKey && "Shift",
                    e.code.replace(/^Key|^Digit/, ""),
                  ]
                    .filter(Boolean)
                    .join(" + ");
                  setBinding(null);
                  update({ hotkey });
                }}
              >
                {binding === "clip" ? (
                  "اضغط الاختصار الجديد أو Esc للإلغاء"
                ) : (
                  <kbd dir="ltr">{c.hotkey}</kbd>
                )}
                تعديل
              </button>
              <p>
                يعمل الاختصار على مستوى النظام حتى عند تصغير التطبيق إلى علبة
                النظام.
              </p>
              <hr />
              <h2>
                <Camera />
                اختصار لقطة الشاشة (الشاشة النشطة)
              </h2>
              <button
                className="field"
                onClick={() => setBinding("screenshot")}
                onBlur={() =>
                  setBinding((b) => (b === "screenshot" ? null : b))
                }
                onKeyDown={(e) => {
                  if (binding !== "screenshot") return;
                  e.preventDefault();
                  if (e.key === "Escape") {
                    setBinding(null);
                    return;
                  }
                  if (
                    !/^(Key[A-Z]|Digit\d|Numpad\d|F\d{1,2}|PrintScreen)$/.test(
                      e.code,
                    )
                  )
                    return;
                  const screenshot_hotkey = [
                    e.ctrlKey && "Ctrl",
                    e.altKey && "Alt",
                    e.shiftKey && "Shift",
                    e.code.replace(/^Key|^Digit/, ""),
                  ]
                    .filter(Boolean)
                    .join(" + ");
                  setBinding(null);
                  update({ screenshot_hotkey });
                }}
              >
                {binding === "screenshot" ? (
                  "اضغط الاختصار الجديد أو Esc للإلغاء"
                ) : (
                  <kbd dir="ltr">{c.screenshot_hotkey}</kbd>
                )}
                تعديل
              </button>
              <Toggle
                value={c.screenshot_clipboard}
                onChange={(v) => update({ screenshot_clipboard: v })}
              >
                نسخ لقطة الشاشة تلقائيًا للحافظة
              </Toggle>
              <p>
                تُلتقط الشاشة التي يوجد عليها مؤشر الفأرة فقط وتُحفظ بصيغة PNG
                أصلية داخل مجلد Screenshots.
              </p>
            </section>
            <ReadinessCard />
          </div>
        )}
        {!error && tab !== 1 && (
          <p className="mt-4 flex gap-2 items-center">
            <Check size={15} />
            {saving ? "جارٍ الحفظ…" : "تُحفظ التغييرات تلقائيًا"}
          </p>
        )}
      </main>
    </div>
  );
}
createRoot(document.getElementById("root")!).render(<App />);
