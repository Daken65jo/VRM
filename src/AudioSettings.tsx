import { useState, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Headphones, MessagesSquare, Mic, MicOff } from "lucide-react";
import type { Config } from "./model";
type Device = { id: string; name: string; mic: boolean };
type Meter = {
  connected: boolean;
  multiple: boolean;
  isolated: boolean;
  isolation_failed: boolean;
  discord_pid: number | null;
  session_matched: boolean;
  levels: number[];
  online: boolean[];
};
export function AudioSettings({
  c,
  update,
}: {
  c: Config;
  update: (value: Partial<Config>) => void;
}) {
  const [devices, setDevices] = useState<Device[]>([]);
  const [meter, setMeter] = useState<Meter>();
  const [error, setError] = useState(false);
  useEffect(() => {
    let alive = true;
    const refresh = () =>
      invoke<Device[]>("audio_devices")
        .then((list) => {
          if (alive) {
            setDevices(list);
            setError(false);
          }
        })
        .catch(() => setError(true));
    const hooks = [
      listen<Meter>("audio-meter", (e) => setMeter(e.payload)),
      listen("audio-devices-changed", refresh),
    ];
    refresh();
    void invoke("audio_preview", { open: true });
    return () => {
      alive = false;
      void invoke("audio_preview", { open: false });
      hooks.forEach((h) => void h.then((remove) => remove()));
    };
  }, []);
  function selector(
    field: "audio_device" | "chat_device" | "mic_input",
    title: string,
  ) {
    const items = devices.filter((d) => d.mic === (field === "mic_input"));
    const value = c[field];
    return (
      <label>
        {title}
        <select
          value={value}
          onChange={(e) => update({ [field]: e.target.value })}
        >
          <option value="default">جهاز النظام الافتراضي</option>
          <option value="communications">جهاز الاتصالات الافتراضي</option>
          {items.map((d) => (
            <option key={d.id} value={d.id}>
              {d.name}
            </option>
          ))}
          {!["default", "off", "communications"].includes(value) &&
            !items.some((i) => i.id === value) && (
              <option value={value}>الجهاز المحدد غير متصل</option>
            )}
          <option value="off">معطّل</option>
        </select>
      </label>
    );
  }
  function level(i: number) {
    const v = meter?.levels[i] ?? 0;
    const pct = Math.min(
      100,
      Math.max(0, 100 + 40 * Math.log10(Math.max(v, 0.001))),
    );
    return (
      <div className="flex items-center gap-3">
        <div
          role="meter"
          aria-label="مستوى الصوت"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={Math.round(pct)}
          dir="ltr"
          className="flex-1 h-2 rounded-full bg-slate-800 overflow-hidden"
        >
          <div
            className="h-full rounded-full transition-all duration-75"
            style={{
              width: pct + "%",
              background: v > 0.94 ? "#fb7185" : "var(--cyan)",
            }}
          />
        </div>
        <small dir="ltr">
          {v > 0 ? Math.round(20 * Math.log10(v)) + " dB" : "−∞ dB"}
        </small>
      </div>
    );
  }
  return (
    <div className="grid gap-4">
      {error && <p role="alert">تعذّر تحميل أجهزة الصوت.</p>}
      <section className="panel grid gap-3">
        <h2>
          <Headphones />
          المسار 1 — صوت اللعبة{" "}
          {c.isolate_discord && (
            <small
              className={
                meter?.isolated
                  ? "ready"
                  : meter?.isolation_failed
                    ? "text-amber-300"
                    : ""
              }
            >
              {meter?.isolated && meter.discord_pid
                ? `عزل نشط (PID: ${meter.discord_pid})`
                : meter?.isolation_failed
                  ? "تعذّر العزل التلقائي — صامت لمنع التداخل"
                  : "بانتظار Discord"}
            </small>
          )}
        </h2>
        {selector("audio_device", "جهاز التشغيل")}
        <label className="flex items-center gap-2">
          <input
            type="checkbox"
            className="audio-check"
            checked={c.isolate_discord}
            onChange={(e) => update({ isolate_discord: e.target.checked })}
          />
          عزل صوت Discord تلقائيًا
        </label>
        {c.isolate_discord && (
          <p>
            {meter?.isolated && meter.discord_pid
              ? `يتم استبعاد عملية Discord (PID: ${meter.discord_pid}${meter.session_matched ? " · جلسة صوت نشطة" : ""}) من صوت اللعبة بالكامل.`
              : meter?.isolation_failed
                ? "لن يعود المسار تلقائيًا إلى الالتقاط المختلط حفاظًا على العزل."
                : "عند تشغيل Discord، يُلتقط صوت جميع التطبيقات الأخرى. يُستخدم جهاز التشغيل المحدد عند إغلاق Discord."}
          </p>
        )}
        {level(0)}
      </section>
      <section className="panel grid gap-3">
        <h2>
          <MessagesSquare />
          المسار 2 — صوت الديسكورد{" "}
          <small className={meter?.connected ? "ready" : ""}>
            {meter?.multiple
              ? "تعمل عدة نسخ نشطة من Discord"
              : meter?.connected && meter.discord_pid
                ? `عزل نشط (PID: ${meter.discord_pid})`
                : "بانتظار تشغيل Discord"}
          </small>
        </h2>
        <div className="choices">
          {["عزل تطبيق Discord تلقائيًا", "جهاز صوتي محدد"].map((label, i) => (
            <button
              key={label}
              aria-pressed={c.auto_chat === (i === 0)}
              onClick={() => update({ auto_chat: i === 0 })}
            >
              {label}
            </button>
          ))}
        </div>
        {!c.auto_chat && selector("chat_device", "جهاز المحادثة")}
        {meter?.multiple && <p>أغلق النسخ الإضافية لاستئناف العزل التلقائي.</p>}
        {level(1)}
      </section>
      <section className="panel grid gap-3">
        <h2>
          <Mic />
          المسار 3 — المايكروفون
        </h2>
        {selector("mic_input", "جهاز الإدخال")}
        <div className="flex gap-5 items-center">
          <label className="flex-1">
            تضخيم الصوت <bdi>{c.mic_gain}%</bdi>
            <input
              className="audio-range"
              dir="ltr"
              type="range"
              min="0"
              max="200"
              value={c.mic_gain}
              onChange={(e) => update({ mic_gain: e.target.valueAsNumber })}
            />
          </label>
          <button
            className="flex items-center gap-2"
            aria-pressed={c.mic_muted}
            onClick={() => update({ mic_muted: !c.mic_muted })}
          >
            {c.mic_muted ? (
              <>
                <MicOff />
                إلغاء الكتم
              </>
            ) : (
              <>
                <Mic />
                كتم الميكروفون
              </>
            )}
          </button>
        </div>
        {!c.mic_muted && c.mic_input !== "off" && meter && !meter.online[2] && (
          <p>الميكروفون غير متاح. ستُستأنف المحاولة تلقائيًا.</p>
        )}
        {level(2)}
      </section>
    </div>
  );
}
