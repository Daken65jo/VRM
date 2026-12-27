import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  AlertTriangle,
  Check,
  Copy,
  FolderOpen,
  Maximize,
  Pause,
  Play,
  RotateCcw,
  Scissors,
  Send,
  Volume2,
  VolumeX,
  X,
} from "lucide-react";
import { clock, type Clip } from "./Library";

type Playback = {
  time?: number;
  duration?: number;
  paused: boolean;
  error?: string;
  ended?: boolean;
};

type DiscordPlan = {
  cap_mb: number;
  budget_mib: number;
  hard_cap_bytes: number;
  duration_sec: number;
  audio_kbps: number;
  video_kbps: number;
  max_height: number;
  target_fps: number | null;
  scale_label: string;
  warning: string | null;
};

type ExportProgress = {
  job_id: number;
  percent: number;
  stage: string;
  done: boolean;
  cancelled: boolean;
  error: string | null;
  output_path: string | null;
  output_name: string | null;
  size_bytes: number | null;
  replaced: boolean;
};

const names: Record<string, string> = {
  "Game Audio": "صوت اللعبة",
  "Discord Chat": "صوت الديسكورد",
  Microphone: "المايكروفون",
};

const TRACK_COLORS = [
  { fill: "#2dd4bf", dim: "#2b4749", accent: "#10b981" }, // Track 1: Teal/Emerald
  { fill: "#60a5fa", dim: "#2a3852", accent: "#6366f1" }, // Track 2: Blue/Indigo
  { fill: "#fbbf24", dim: "#4a3d24", accent: "#f59e0b" }, // Track 3: Amber/Orange
];

function trackName(title: string, index: number) {
  return (
    names[title] ??
    (!title || /^soundhandler|^audiohandler/i.test(title)
      ? "مسار " + (index + 1)
      : title)
  );
}

function clockMs(sec: number) {
  const safe = Math.max(0, sec);
  const totalCs = Math.floor(safe * 100);
  const cs = totalCs % 100;
  const s = Math.floor(totalCs / 100);
  const parts = [
    ...(s >= 3600 ? [Math.floor(s / 3600)] : []),
    Math.floor(s / 60) % 60,
    s % 60,
  ].map((v) => String(v).padStart(2, "0"));
  return `${parts.join(":")}.${String(cs).padStart(2, "0")}`;
}

function formatMb(bytes: number) {
  return (bytes / 1_000_000).toFixed(2) + " MB";
}

function WaveformCanvas({
  peaks,
  color,
  dimColor,
  muted,
  gain,
}: {
  peaks?: number[];
  color: string;
  dimColor: string;
  muted: boolean;
  gain: number;
}) {
  const canvasRef = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const draw = () => {
      const rect = canvas.getBoundingClientRect();
      const w = Math.max(1, Math.floor(rect.width));
      const h = Math.max(1, Math.floor(rect.height));
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(h * dpr)) {
        canvas.width = Math.round(w * dpr);
        canvas.height = Math.round(h * dpr);
      }
      const ctx = canvas.getContext("2d");
      if (!ctx) return;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, w, h);

      const mid = h / 2;
      // Subtle center baseline (also acts as clean placeholder while peaks load)
      ctx.fillStyle = muted ? "#242c37" : "#253140";
      ctx.fillRect(0, mid - 0.5, w, 1);

      if (!peaks || peaks.length === 0) return;

      const scale = muted ? 0.35 : Math.max(0.15, Math.min(1.35, gain / 100));
      const maxBarH = (h - 6) / 2;
      const barStep = w / peaks.length;
      const barW = Math.max(1, barStep - 0.7);
      ctx.fillStyle = muted ? dimColor : color;

      for (let i = 0; i < peaks.length; i++) {
        const v = peaks[i];
        if (v <= 0) continue;
        const bh = Math.max(1.5, Math.min(maxBarH, (v / 255) * maxBarH * scale));
        ctx.fillRect(i * barStep, mid - bh, barW, bh * 2);
      }
    };
    draw();
    const ro = new ResizeObserver(draw);
    ro.observe(canvas);
    return () => ro.disconnect();
  }, [peaks, color, dimColor, muted, gain]);

  return <canvas ref={canvasRef} className="wf-canvas" />;
}

export function Preview({ clip, close }: { clip: Clip; close: () => void }) {
  const area = useRef<HTMLDivElement>(null);
  const lanesRef = useRef<HTMLDivElement>(null);
  const [token] = useState(() => crypto.randomUUID());
  const [state, setState] = useState<Playback>({ paused: false });
  const [error, setError] = useState("");
  const [speed, setSpeed] = useState("1");
  const [seek, setSeek] = useState<number>();
  const [levels, setLevels] = useState(() =>
    clip.audio.slice(0, 3).map(() => ({ gain: 100, mute: false })),
  );
  const [waveforms, setWaveforms] = useState<number[][]>([]);
  const timer = useRef(0);
  const scrub = useRef({
    active: false,
    moved: false,
    wasPlaying: false,
    timer: 0,
    last: 0,
  });
  const trimDrag = useRef<null | "in" | "out">(null);

  // Batch 5: Trim & Discord Smart Export state
  const initialDuration = Math.max(clip.duration_ms / 1000, 0);
  const [panel, setPanel] = useState<null | "trim" | "discord">(null);
  const [trimStart, setTrimStart] = useState(0);
  const [trimEnd, setTrimEnd] = useState(initialDuration);
  const [trimTouched, setTrimTouched] = useState(false);
  const [trimMode, setTrimMode] = useState<"lossless" | "audio_mix">(
    "lossless",
  );
  const [replaceOriginal, setReplaceOriginal] = useState(false);
  const [discordPreset, setDiscordPreset] = useState<10 | 20 | 50>(20);
  const [plan, setPlan] = useState<DiscordPlan | null>(null);
  const [planError, setPlanError] = useState("");
  const [jobId, setJobId] = useState<number | null>(null);
  const [progress, setProgress] = useState<ExportProgress | null>(null);
  const [copied, setCopied] = useState(false);
  const [actionError, setActionError] = useState("");

  const duration = state.duration || initialDuration;
  const maxDur = Math.max(duration, 0.2);
  const pos = seek ?? state.time ?? 0;

  useEffect(() => {
    if (!trimTouched && duration > 0) {
      setTrimEnd(duration);
    } else if (duration > 0 && trimEnd > duration) {
      setTrimEnd(duration);
    }
  }, [duration, trimTouched, trimEnd]);

  // Non-blocking background waveform peak fetch
  useEffect(() => {
    let alive = true;
    setWaveforms([]);
    if (clip.audio.length > 0) {
      invoke<number[][]>("clip_waveforms", { id: clip.id })
        .then((data) => {
          if (alive) setWaveforms(data);
        })
        .catch(() => {});
    }
    return () => {
      alive = false;
    };
  }, [clip.id, clip.audio.length]);

  function send(control: unknown) {
    void invoke("preview_control", { token, control }).catch((e) =>
      setError(String(e)),
    );
  }

  function clientXToTime(clientX: number, el: HTMLElement) {
    const rect = el.getBoundingClientRect();
    const ratio = Math.max(
      0,
      Math.min(1, (clientX - rect.left) / Math.max(rect.width, 1)),
    );
    return ratio * maxDur;
  }

  function scheduleScrub(t: number) {
    scrub.current.last = t;
    if (!scrub.current.timer) {
      scrub.current.timer = window.setTimeout(() => {
        scrub.current.timer = 0;
        if (scrub.current.active) {
          send({ scrub: scrub.current.last });
        }
      }, 60);
    }
  }

  function onTimelinePointerDown(e: React.PointerEvent<HTMLDivElement>) {
    if (e.button !== 0 || trimDrag.current) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    const t = clientXToTime(e.clientX, e.currentTarget);
    scrub.current.active = true;
    scrub.current.moved = false;
    scrub.current.wasPlaying = !state.paused;
    scrub.current.last = t;
    setSeek(t);
    if (!state.paused) {
      send({ pause: true });
    }
    send({ scrub: t });
  }

  function onTimelinePointerMove(e: React.PointerEvent<HTMLDivElement>) {
    if (!scrub.current.active) return;
    const t = clientXToTime(e.clientX, e.currentTarget);
    scrub.current.moved = true;
    setSeek(t);
    scheduleScrub(t);
  }

  function finishTimelineScrub(clientX: number, el: HTMLElement) {
    if (!scrub.current.active) return;
    clearTimeout(scrub.current.timer);
    scrub.current.timer = 0;
    const t = clientXToTime(clientX, el);
    const resume = scrub.current.wasPlaying;
    scrub.current.active = false;
    scrub.current.wasPlaying = false;
    setSeek(undefined);
    send({ seek: t });
    if (resume) {
      send({ pause: false });
    }
  }

  function startTrimHandleDrag(
    which: "in" | "out",
    e: React.PointerEvent<HTMLDivElement>,
  ) {
    if (exporting || e.button !== 0) return;
    e.stopPropagation();
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    trimDrag.current = which;
    scrub.current.active = true;
    scrub.current.wasPlaying = !state.paused;
    if (!state.paused) {
      send({ pause: true });
    }
  }

  function moveTrimHandleDrag(e: React.PointerEvent<HTMLDivElement>) {
    if (!trimDrag.current || !lanesRef.current) return;
    e.stopPropagation();
    const raw = clientXToTime(e.clientX, lanesRef.current);
    setTrimTouched(true);
    if (trimDrag.current === "in") {
      const clamped = Math.max(0, Math.min(raw, Math.max(0, trimEnd - 0.2)));
      setTrimStart(clamped);
      setSeek(clamped);
      scheduleScrub(clamped);
    } else {
      const clamped = Math.min(maxDur, Math.max(raw, trimStart + 0.2));
      setTrimEnd(clamped);
      setSeek(clamped);
      scheduleScrub(clamped);
    }
  }

  function endTrimHandleDrag(e: React.PointerEvent<HTMLDivElement>) {
    if (!trimDrag.current || !lanesRef.current) return;
    e.stopPropagation();
    const which = trimDrag.current;
    trimDrag.current = null;
    clearTimeout(scrub.current.timer);
    scrub.current.timer = 0;
    const raw = clientXToTime(e.clientX, lanesRef.current);
    const target =
      which === "in"
        ? Math.max(0, Math.min(raw, Math.max(0, trimEnd - 0.2)))
        : Math.min(maxDur, Math.max(raw, trimStart + 0.2));
    if (which === "in") setTrimStart(target);
    else setTrimEnd(target);
    const resume = scrub.current.wasPlaying;
    scrub.current.active = false;
    scrub.current.wasPlaying = false;
    setSeek(undefined);
    send({ seek: target });
    if (resume) {
      send({ pause: false });
    }
  }

  function updateTrimStart(val: number) {
    const clamped = Math.max(0, Math.min(val, Math.max(0, trimEnd - 0.2)));
    setTrimTouched(true);
    setTrimStart(clamped);
    send({ seek: clamped });
  }

  function updateTrimEnd(val: number) {
    const clamped = Math.min(maxDur, Math.max(val, trimStart + 0.2));
    setTrimTouched(true);
    setTrimEnd(clamped);
    send({ seek: clamped });
  }

  function change(index: number, patch: { gain?: number; mute?: boolean }) {
    const next = levels.map((v, i) => (i === index ? { ...v, ...patch } : v));
    setLevels(next);
    clearTimeout(timer.current);
    const apply = () =>
      send({ mix: next.map((v) => (v.mute ? 0 : v.gain / 100)) });
    if (patch.mute !== undefined) apply();
    else timer.current = window.setTimeout(apply, 90);
  }

  useEffect(() => {
    let alive = true;
    const box = () => {
      const { x, y, width, height } = area.current!.getBoundingClientRect();
      return [x, y, width, height].map((n) => Math.round(n * devicePixelRatio));
    };
    const resize = new ResizeObserver(() => send({ bounds: box() }));
    const sub = listen<[string, Playback]>("preview-state", (e) => {
      const [key, data] = e.payload;
      if (key !== token || !alive) return;
      if (data.error || data.ended)
        setError((old) => old || data.error || "توقّف المشغّل");
      else setState(data);
    });
    void sub
      .then(async () => {
        if (!alive) return;
        await invoke("preview_open", { token, id: clip.id, bounds: box() });
        if (alive) resize.observe(area.current!);
        else send("close");
      })
      .catch((e) => setError(String(e)));
    return () => {
      alive = false;
      clearTimeout(timer.current);
      clearTimeout(scrub.current.timer);
      resize.disconnect();
      send("close");
      void sub.then((f) => f());
    };
  }, [clip.id, token]);

  useEffect(() => {
    const sub = listen<ExportProgress>("export-progress", (e) => {
      const data = e.payload;
      if (jobId !== null && data.job_id !== jobId) return;
      setProgress(data);
      if (data.done) {
        setJobId(null);
      }
    });
    return () => {
      void sub.then((f) => f());
    };
  }, [jobId]);

  const trimDuration = Math.max(0, trimEnd - trimStart);

  useEffect(() => {
    if (panel !== "discord" || trimDuration < 0.2) {
      setPlan(null);
      setPlanError("");
      return;
    }
    let live = true;
    invoke<DiscordPlan>("export_plan", {
      durationSec: trimDuration,
      presetMb: discordPreset,
      hasAudio: levels.length > 0,
    })
      .then((res) => {
        if (live) {
          setPlan(res);
          setPlanError("");
        }
      })
      .catch((e) => {
        if (live) {
          setPlan(null);
          setPlanError(String(e));
        }
      });
    return () => {
      live = false;
    };
  }, [panel, trimDuration, discordPreset, levels.length]);

  useEffect(() => {
    function key(e: KeyboardEvent) {
      if (e.key === "Escape") close();
      if (
        e.code === "Space" &&
        !(e.target instanceof HTMLInputElement) &&
        !(e.target instanceof HTMLSelectElement)
      ) {
        e.preventDefault();
        if (!e.repeat) send({ pause: !state.paused });
      }
    }
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  });

  const activeMix = levels.map((v) => (v.mute ? 0 : v.gain / 100));
  const exporting = jobId !== null;
  const playPct = Math.max(0, Math.min(100, (pos / maxDur) * 100));
  const startPct = Math.max(0, Math.min(100, (trimStart / maxDur) * 100));
  const endPct = Math.max(0, Math.min(100, (trimEnd / maxDur) * 100));
  const ticks = [0, 0.25, 0.5, 0.75, 1];

  async function runTrim() {
    setActionError("");
    setCopied(false);
    setProgress(null);
    try {
      const id = await invoke<number>("export_trim", {
        req: {
          clip_id: clip.id,
          start: trimStart,
          end: trimEnd,
          mode: trimMode,
          mix: activeMix,
          replace: replaceOriginal,
        },
      });
      setJobId(id);
    } catch (e) {
      setActionError(String(e));
    }
  }

  async function runDiscordExport() {
    setActionError("");
    setCopied(false);
    setProgress(null);
    try {
      const id = await invoke<number>("export_discord", {
        req: {
          clip_id: clip.id,
          start: trimStart,
          end: trimEnd,
          preset_mb: discordPreset,
          mix: activeMix,
        },
      });
      setJobId(id);
    } catch (e) {
      setActionError(String(e));
    }
  }

  async function copyExported(path: string) {
    setActionError("");
    try {
      await invoke("copy_file_to_clipboard", { path });
      setCopied(true);
      window.setTimeout(() => setCopied(false), 3000);
    } catch (e) {
      setActionError(String(e));
    }
  }

  async function openExported(path: string) {
    setActionError("");
    try {
      await invoke("reveal_file", { path });
    } catch (e) {
      setActionError(String(e));
    }
  }

  return (
    <div
      className="preview"
      role="dialog"
      aria-modal="true"
      aria-label="معاينة المقطع"
    >
      <div className="flex items-center justify-between gap-4">
        <button onClick={close} title="إغلاق المشغّل">
          <X />
        </button>
        <bdi className="truncate">{clip.file_name}</bdi>
        <button
          className={
            "export-toggle flex items-center gap-2 whitespace-nowrap " +
            (panel ? "active" : "")
          }
          aria-pressed={panel !== null}
          onClick={() => setPanel((p) => (p ? null : "trim"))}
        >
          <Scissors size={16} />
          القص والتصدير
        </button>
      </div>
      {error && !progress?.replaced && <p role="alert">{error}</p>}
      <div className="surface" ref={area} />

      {/* Multi-Track Waveform Editor Timeline (strict LTR time axis) */}
      <section className="timeline-editor" dir="ltr" aria-label="الخط الزمني والمسارات الصوتية">
        <div className="timeline-head">
          <div className="timeline-controls">
            <button
              title={state.paused ? "تشغيل" : "إيقاف مؤقت"}
              onClick={() => send({ pause: !state.paused })}
            >
              {state.paused ? <Play size={18} /> : <Pause size={18} />}
            </button>
            <span className="timeline-clock">
              <b>{clockMs(pos)}</b> / {clock(duration)}
            </span>
            <select
              aria-label="سرعة التشغيل"
              value={speed}
              onChange={(e) => {
                setSpeed(e.target.value);
                send({ speed: Number(e.target.value) });
              }}
            >
              {[0.5, 1, 1.5, 2].map((s) => (
                <option key={s} value={s}>
                  {s}×
                </option>
              ))}
            </select>
            <button
              title="ملء الشاشة"
              onClick={() => void invoke("preview_fullscreen")}
            >
              <Maximize size={17} />
            </button>
          </div>
          <div
            className="timeline-ruler"
            role="slider"
            aria-label="موضع التشغيل"
            aria-valuemin={0}
            aria-valuemax={Math.round(maxDur * 100) / 100}
            aria-valuenow={Math.round(pos * 100) / 100}
            tabIndex={0}
            onPointerDown={onTimelinePointerDown}
            onPointerMove={onTimelinePointerMove}
            onPointerUp={(e) => finishTimelineScrub(e.clientX, e.currentTarget)}
            onPointerCancel={(e) => finishTimelineScrub(e.clientX, e.currentTarget)}
          >
            <div className="ruler-ticks">
              {ticks.map((f) => (
                <span key={f} style={{ left: f * 100 + "%" }}>
                  {clock(f * duration)}
                </span>
              ))}
            </div>
            <div className="ruler-bar">
              <div className="ruler-played" style={{ width: playPct + "%" }} />
            </div>
            <div className="playhead-cap" style={{ left: playPct + "%" }} />
          </div>
        </div>

        <div className="timeline-body">
          <div className="track-col">
            {levels.length > 0 ? (
              levels.map((v, i) => {
                const name = trackName(clip.audio[i].title, i);
                const palette = TRACK_COLORS[i % TRACK_COLORS.length];
                return (
                  <div
                    key={i}
                    className="track-ctrl"
                    style={{ borderLeftColor: palette.accent }}
                  >
                    <button
                      title={"كتم " + name}
                      aria-pressed={v.mute}
                      onClick={() => change(i, { mute: !v.mute })}
                    >
                      {v.mute ? <VolumeX size={16} /> : <Volume2 size={16} />}
                    </button>
                    <span className="track-label truncate" dir="rtl" title={name}>
                      {name}
                    </span>
                    <input
                      aria-label={name}
                      type="range"
                      min={0}
                      max={200}
                      value={v.gain}
                      style={{ accentColor: palette.fill }}
                      onChange={(e) =>
                        change(i, { gain: e.target.valueAsNumber })
                      }
                    />
                    <small>{v.mute ? 0 : v.gain}%</small>
                  </div>
                );
              })
            ) : (
              <div className="track-ctrl" style={{ borderLeftColor: "#35e6d4" }}>
                <span className="track-label" dir="rtl">
                  الفيديو (بدون صوت)
                </span>
              </div>
            )}
          </div>

          <div
            ref={lanesRef}
            className="lanes-col"
            onPointerDown={onTimelinePointerDown}
            onPointerMove={onTimelinePointerMove}
            onPointerUp={(e) => finishTimelineScrub(e.clientX, e.currentTarget)}
            onPointerCancel={(e) => finishTimelineScrub(e.clientX, e.currentTarget)}
          >
            {levels.length > 0 ? (
              levels.map((v, i) => {
                const palette = TRACK_COLORS[i % TRACK_COLORS.length];
                return (
                  <div key={i} className="wf-lane">
                    <WaveformCanvas
                      peaks={waveforms[i]}
                      color={palette.fill}
                      dimColor={palette.dim}
                      muted={v.mute}
                      gain={v.gain}
                    />
                  </div>
                );
              })
            ) : (
              <div className="wf-lane" />
            )}

            {/* Trim Highlight & Draggable In/Out Handles over Waveform Lanes */}
            {panel && (
              <>
                <div
                  className="trim-mask"
                  style={{ left: 0, width: startPct + "%" }}
                />
                <div
                  className="trim-mask"
                  style={{
                    left: endPct + "%",
                    width: Math.max(0, 100 - endPct) + "%",
                  }}
                />
                <div
                  className="trim-window"
                  style={{
                    left: startPct + "%",
                    width: Math.max(0, endPct - startPct) + "%",
                  }}
                />
                <div
                  className="trim-handle trim-in"
                  role="slider"
                  aria-label="بداية القص (In)"
                  aria-valuemin={0}
                  aria-valuemax={Math.round(maxDur * 100) / 100}
                  aria-valuenow={Math.round(trimStart * 100) / 100}
                  style={{ left: startPct + "%" }}
                  onPointerDown={(e) => startTrimHandleDrag("in", e)}
                  onPointerMove={moveTrimHandleDrag}
                  onPointerUp={endTrimHandleDrag}
                  onPointerCancel={endTrimHandleDrag}
                />
                <div
                  className="trim-handle trim-out"
                  role="slider"
                  aria-label="نهاية القص (Out)"
                  aria-valuemin={0}
                  aria-valuemax={Math.round(maxDur * 100) / 100}
                  aria-valuenow={Math.round(trimEnd * 100) / 100}
                  style={{ left: endPct + "%" }}
                  onPointerDown={(e) => startTrimHandleDrag("out", e)}
                  onPointerMove={moveTrimHandleDrag}
                  onPointerUp={endTrimHandleDrag}
                  onPointerCancel={endTrimHandleDrag}
                />
              </>
            )}

            {/* Unified Playhead Line spanning all lanes */}
            <div className="playhead-line" style={{ left: playPct + "%" }} />
          </div>
        </div>
      </section>

      {panel && (
        <section className="export-drawer" aria-label="أدوات القص والتصدير">
          <div className="trim-head">
            <div className="export-tabs">
              <button
                aria-pressed={panel === "trim"}
                disabled={exporting}
                onClick={() => setPanel("trim")}
              >
                <Scissors size={15} />
                قص سريع
              </button>
              <button
                aria-pressed={panel === "discord"}
                disabled={exporting}
                onClick={() => setPanel("discord")}
              >
                <Send size={15} />
                تصدير لـ Discord
              </button>
            </div>
            <div className="trim-readouts" dir="ltr">
              <span>
                In <b>{clockMs(trimStart)}</b>
              </span>
              <span>
                Out <b>{clockMs(trimEnd)}</b>
              </span>
              <span className="trim-len">{clockMs(trimDuration)}</span>
            </div>
            <div className="trim-marks">
              <button
                type="button"
                disabled={exporting}
                onClick={() => updateTrimStart(pos)}
              >
                تعيين البداية هنا
              </button>
              <button
                type="button"
                disabled={exporting}
                onClick={() => updateTrimEnd(pos)}
              >
                تعيين النهاية هنا
              </button>
              <button
                type="button"
                disabled={exporting}
                title="إعادة تعيين النطاق"
                onClick={() => {
                  setTrimTouched(false);
                  setTrimStart(0);
                  setTrimEnd(duration);
                }}
              >
                <RotateCcw size={14} />
              </button>
            </div>
          </div>

          {panel === "trim" && (
            <div className="export-grid">
              <div className="choices">
                <button
                  aria-pressed={trimMode === "lossless"}
                  disabled={exporting}
                  onClick={() => setTrimMode("lossless")}
                >
                  قص فوري بدون إعادة ترميز (3 مسارات)
                </button>
                <button
                  aria-pressed={trimMode === "audio_mix"}
                  disabled={exporting}
                  onClick={() => setTrimMode("audio_mix")}
                >
                  قص مع حفظ تعديلات الصوت
                </button>
              </div>
              <div className="export-row">
                <div className="choices compact">
                  <button
                    aria-pressed={!replaceOriginal}
                    disabled={exporting}
                    onClick={() => setReplaceOriginal(false)}
                  >
                    حفظ كمقطع جديد
                  </button>
                  <button
                    aria-pressed={replaceOriginal}
                    disabled={exporting}
                    onClick={() => setReplaceOriginal(true)}
                  >
                    استبدال الأصلي
                  </button>
                </div>
                <button
                  className="export-primary"
                  disabled={exporting || trimDuration < 0.2}
                  onClick={() => void runTrim()}
                >
                  <Scissors size={16} />
                  بدء القص
                </button>
              </div>
              {replaceOriginal && (
                <p className="export-note">
                  يُكتب الملف المؤقت أولًا ثم يُنقل الأصلي بأمان إلى سلة المحذوفات
                  قبل الاستبدال.
                </p>
              )}
            </div>
          )}

          {panel === "discord" && (
            <div className="export-grid">
              <div className="choices">
                {(
                  [
                    [10, "صارم (< 10 MB)"],
                    [20, "ديسكورد المجاني (< 20 MB)"],
                    [50, "Nitro Basic (< 50 MB)"],
                  ] as const
                ).map(([cap, label]) => (
                  <button
                    key={cap}
                    aria-pressed={discordPreset === cap}
                    disabled={exporting}
                    onClick={() => setDiscordPreset(cap)}
                  >
                    {label}
                  </button>
                ))}
              </div>
              <div className="export-row">
                <div className="plan-info">
                  {plan && (
                    <span>
                      الدقة: <b>{plan.scale_label}</b> · فيديو{" "}
                      <b dir="ltr">{plan.video_kbps} kbps</b>
                      {plan.audio_kbps > 0 && (
                        <>
                          {" "}
                          · صوت <b dir="ltr">{plan.audio_kbps} kbps</b>
                        </>
                      )}{" "}
                      · H.264 MP4
                    </span>
                  )}
                  {planError && <span role="alert">{planError}</span>}
                </div>
                <button
                  className="export-primary"
                  disabled={exporting || !plan || !!planError}
                  onClick={() => void runDiscordExport()}
                >
                  <Send size={16} />
                  تصدير لـ Discord
                </button>
              </div>
              {plan?.warning && (
                <p className="export-warn">
                  <AlertTriangle size={15} />
                  {plan.warning}
                </p>
              )}
            </div>
          )}

          {actionError && <p role="alert">{actionError}</p>}

          {progress && (
            <div className="export-status">
              {!progress.done ? (
                <>
                  <div className="export-progress-head">
                    <span>{progress.stage}</span>
                    <b dir="ltr">{progress.percent}%</b>
                    <button
                      className="export-cancel"
                      onClick={() => void invoke("export_cancel")}
                    >
                      إلغاء
                    </button>
                  </div>
                  <div className="export-bar" dir="ltr">
                    <div style={{ width: progress.percent + "%" }} />
                  </div>
                </>
              ) : progress.error ? (
                <p role="alert">{progress.error}</p>
              ) : progress.cancelled ? (
                <p>{progress.stage}</p>
              ) : (
                <div className="export-result">
                  <div className="min-w-0">
                    <strong className="ready">
                      <Check size={16} />
                      {progress.stage}
                      {progress.size_bytes != null && (
                        <span dir="ltr">
                          {" "}
                          · {formatMb(progress.size_bytes)}
                        </span>
                      )}
                    </strong>
                    {progress.output_name && (
                      <p className="truncate" dir="ltr">
                        {progress.output_name}
                      </p>
                    )}
                  </div>
                  {progress.output_path && (
                    <div className="flex items-center gap-2">
                      <button
                        className="export-action"
                        onClick={() => void copyExported(progress.output_path!)}
                      >
                        <Copy size={15} />
                        {copied ? "تم النسخ (Ctrl+V)" : "نسخ الملف للحافظة"}
                      </button>
                      <button
                        className="export-action"
                        onClick={() => void openExported(progress.output_path!)}
                      >
                        <FolderOpen size={15} />
                        فتح في المجلد
                      </button>
                    </div>
                  )}
                </div>
              )}
            </div>
          )}
        </section>
      )}
    </div>
  );
}
