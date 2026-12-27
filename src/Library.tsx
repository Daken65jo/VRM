import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  AudioLines,
  Camera,
  Check,
  Copy,
  Film,
  FolderOpen,
  Pencil,
  Play,
  Search,
  Star,
  Trash2,
  X,
} from "lucide-react";
import { size } from "./model";
import { Preview } from "./Preview";
import "./library.css";

export type Clip = {
  id: number;
  file_name: string;
  game_name: string;
  duration_ms: number;
  width: number;
  height: number;
  fps: number;
  size_bytes: number;
  created_at: number;
  thumb_path: string;
  is_favorite: boolean;
  audio: { index: number; title: string; channels: number; codec: string }[];
};
type Page = {
  groups: [string, number, number][];
  total: number;
  clips: Clip[];
};
type ScreenshotItem = {
  file_path: string;
  file_name: string;
  created_at: number;
  size_bytes: number;
};
export function clock(sec: number) {
  const s = Math.max(0, Math.floor(sec));
  return [
    ...(s >= 3600 ? [Math.floor(s / 3600)] : []),
    Math.floor(s / 60) % 60,
    s % 60,
  ]
    .map((v) => String(v).padStart(2, "0"))
    .join(":");
}
function Card({
  clip,
  play,
  fail,
}: {
  clip: Clip;
  play: () => void;
  fail: (msg: string) => void;
}) {
  const [thumb, setThumb] = useState("");
  const [editing, setEditing] = useState(false);
  const [tag, setTag] = useState(clip.game_name);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let active = true;
    setThumb("");
    if (clip.thumb_path)
      invoke<string>("thumbnail", { id: clip.id })
        .then((src) => {
          if (active) setThumb(src);
        })
        .catch(() => {});
    return () => {
      active = false;
    };
  }, [clip.id, clip.thumb_path]);
  async function action(action: string) {
    setBusy(true);
    try {
      await invoke("clip_action", {
        id: clip.id,
        action,
        tag: action === "tag" ? tag : null,
      });
      setEditing(false);
      setConfirm(false);
    } catch (e) {
      fail(String(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <article className="clip">
      <button
        className="poster"
        onClick={play}
        title={clip.file_name}
        aria-label={"تشغيل " + clip.file_name}
      >
        {thumb ? <img alt="" src={thumb} /> : <Film />}
        <Play className="playmark" fill="currentColor" />
        <span className="quality" dir="ltr">
          {clip.height ? clip.height + "p · " + clip.fps + " FPS" : "—"}
        </span>
        <span className="duration" dir="ltr">
          {clock(clip.duration_ms / 1000)}
        </span>
      </button>
      <div className="details">
        <div className="flex items-center justify-between gap-2">
          <bdi className="truncate" title={clip.file_name}>
            {clip.file_name}
          </bdi>
          <button
            aria-label="المفضلة"
            disabled={busy}
            aria-pressed={clip.is_favorite}
            onClick={() => action("favorite")}
          >
            <Star fill={clip.is_favorite ? "currentColor" : "none"} />
          </button>
        </div>
        {editing ? (
          <form
            className="flex items-center gap-1"
            onSubmit={(e) => {
              e.preventDefault();
              void action("tag");
            }}
          >
            <input
              aria-label="اسم اللعبة"
              maxLength={120}
              autoFocus
              value={tag}
              onChange={(e) => setTag(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Escape") setEditing(false);
              }}
            />
            <button disabled={!tag.trim() || busy} title="حفظ">
              <Check />
            </button>
            <button
              type="button"
              title="إلغاء"
              onClick={() => setEditing(false)}
            >
              <X />
            </button>
          </form>
        ) : (
          <button
            className="tag"
            title="تعديل اسم اللعبة"
            onClick={() => {
              setEditing(true);
              setTag(clip.game_name);
            }}
          >
            <span className="truncate">{clip.game_name}</span>
            <Pencil size={13} />
          </button>
        )}
        <div className="actions">
          {confirm ? (
            <>
              <button
                className="remove"
                disabled={busy}
                onClick={() => action("trash")}
              >
                نقل إلى سلة المحذوفات
              </button>
              <button onClick={() => setConfirm(false)}>إلغاء</button>
            </>
          ) : (
            <>
              <span dir="ltr">{size(clip.size_bytes)}</span>
              <span
                className="flex gap-1 items-center"
                title="المسارات الصوتية"
              >
                <AudioLines />
                {clip.audio.length}
              </span>
              <button
                className="ms-auto"
                title="فتح المجلد"
                onClick={() => action("folder")}
              >
                <FolderOpen />
              </button>
              <button
                title="حذف المقطع"
                className="remove"
                onClick={() => setConfirm(true)}
              >
                <Trash2 />
              </button>
            </>
          )}
        </div>
      </div>
    </article>
  );
}

function ScreenshotCard({
  item,
  open,
  fail,
}: {
  item: ScreenshotItem;
  open: (src: string, item: ScreenshotItem) => void;
  fail: (msg: string) => void;
}) {
  const [src, setSrc] = useState("");
  const [copied, setCopied] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let live = true;
    invoke<string>("screenshot_data", { path: item.file_path })
      .then((data) => {
        if (live) setSrc(data);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [item.file_path]);

  async function run(action: string) {
    setBusy(true);
    try {
      await invoke("screenshot_action", { path: item.file_path, action });
      if (action === "copy") {
        setCopied(true);
        window.setTimeout(() => setCopied(false), 2000);
      }
      setConfirm(false);
    } catch (e) {
      fail(String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <article className="clip shot-card">
      <button
        className="poster"
        onClick={() => src && open(src, item)}
        title={item.file_name}
      >
        {src ? <img alt={item.file_name} src={src} /> : <Camera />}
        <span className="quality" dir="ltr">
          PNG
        </span>
      </button>
      <div className="details shot-details">
        <bdi className="truncate" title={item.file_name}>
          {item.file_name}
        </bdi>
        <div className="actions">
          {confirm ? (
            <>
              <button
                className="remove"
                disabled={busy}
                onClick={() => void run("trash")}
              >
                نقل لسلة المحذوفات
              </button>
              <button onClick={() => setConfirm(false)}>إلغاء</button>
            </>
          ) : (
            <>
              <span dir="ltr">{size(item.size_bytes)}</span>
              <button
                className="ms-auto"
                title={copied ? "تم النسخ!" : "نسخ الصورة للحافظة"}
                disabled={busy}
                onClick={() => void run("copy")}
              >
                {copied ? <Check className="ready" /> : <Copy />}
              </button>
              <button
                title="فتح المجلد"
                onClick={() => void run("folder")}
              >
                <FolderOpen />
              </button>
              <button
                title="حذف لقطة الشاشة"
                className="remove"
                onClick={() => setConfirm(true)}
              >
                <Trash2 />
              </button>
            </>
          )}
        </div>
      </div>
    </article>
  );
}

export function Library() {
  const viewport = useRef<HTMLDivElement>(null);
  const [columns, setColumns] = useState(3);
  const [game, setGame] = useState<string | null>(null);
  const [favorite, setFavorite] = useState(false);
  const [showShots, setShowShots] = useState(false);
  const [shots, setShots] = useState<ScreenshotItem[]>([]);
  const [lightbox, setLightbox] = useState<{
    src: string;
    item: ScreenshotItem;
  }>();
  const [search, setSearch] = useState("");
  const [sort, setSort] = useState("new");
  const [revision, setRevision] = useState(0);
  const [error, setError] = useState("");
  const [playing, setPlaying] = useState<Clip>();
  const [page, setPage] = useState<Page & { offset: number }>({
    offset: 0,
    total: 0,
    clips: [],
    groups: [],
  });
  const fail = useCallback((msg: string) => setError(msg), []);
  const refreshShots = useCallback(() => {
    invoke<ScreenshotItem[]>("screenshots_list")
      .then(setShots)
      .catch(() => {});
  }, []);
  const grid = useVirtualizer({
    count: Math.ceil(page.total / columns),
    getScrollElement: () => viewport.current,
    estimateSize: () => 270,
    overscan: 2,
  });
  const rows = grid.getVirtualItems();
  const offset = Math.floor(((rows[0]?.index ?? 0) * columns) / 60) * 60;
  useEffect(() => {
    const view = viewport.current!;
    const observer = new ResizeObserver(() =>
      setColumns(
        Math.max(1, Math.min(6, Math.floor((view.clientWidth + 14) / 250))),
      ),
    );
    observer.observe(view);
    refreshShots();
    let timer = 0;
    const hooks = [
      listen("library-change", () => {
        if (!timer)
          timer = window.setTimeout(() => {
            timer = 0;
            setRevision((v) => v + 1);
          }, 180);
      }),
      listen("screenshot-taken", refreshShots),
      listen<string>("library-error", (e) => setError(e.payload)),
    ];
    return () => {
      observer.disconnect();
      clearTimeout(timer);
      hooks.forEach((h) => void h.then((f) => f()));
    };
  }, [refreshShots]);
  useEffect(() => {
    viewport.current?.scrollTo(0, 0);
  }, [sort, search, game, favorite, showShots]);
  useEffect(() => {
    let live = true;
    const timer = setTimeout(() => {
      void invoke<Page>("clips", {
        filter: { sort, game, favorite, search: search.trim(), offset },
      })
        .then((data) => {
          if (!live) return;
          if (game && !search && !data.groups.some((g) => g[0] === game))
            setGame(null);
          setPage({ ...data, offset });
        })
        .catch((e) => {
          if (live) fail(String(e));
        });
    }, 40);
    return () => {
      clearTimeout(timer);
      live = false;
    };
  }, [revision, offset, sort, game, favorite, search, fail]);

  const filteredShots = shots
    .filter(
      (s) =>
        !search.trim() ||
        s.file_name.toLowerCase().includes(search.trim().toLowerCase()),
    )
    .sort((a, b) => {
      if (sort === "old") return a.created_at - b.created_at;
      if (sort === "large") return b.size_bytes - a.size_bytes;
      if (sort === "small") return a.size_bytes - b.size_bytes;
      return b.created_at - a.created_at;
    });

  return (
    <section className="library">
      <div className="tools">
        <label>
          <Search size={17} />
          <input
            type="search"
            aria-label="البحث في المكتبة"
            placeholder="ابحث باسم الملف أو اللعبة"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
        </label>
        <select
          aria-label="ترتيب المقاطع"
          value={sort}
          onChange={(e) => setSort(e.target.value)}
        >
          <option value="new">الأحدث للأقدم</option>
          <option value="old">الأقدم للأحدث</option>
          <option value="large">الأكبر حجمًا</option>
          <option value="small">الأصغر حجمًا</option>
        </select>
      </div>
      <div className="pills">
        <button
          aria-pressed={!favorite && !game && !showShots}
          onClick={() => {
            setGame(null);
            setFavorite(false);
            setShowShots(false);
          }}
        >
          الكل <b>{page.groups.reduce((s, g) => s + g[1], 0)}</b>
        </button>
        <button
          aria-pressed={favorite && !showShots}
          onClick={() => {
            setGame(null);
            setFavorite(true);
            setShowShots(false);
          }}
        >
          المفضلة <b>{page.groups.reduce((s, g) => s + g[2], 0)}</b>
        </button>
        <button
          aria-pressed={showShots}
          onClick={() => {
            setGame(null);
            setFavorite(false);
            setShowShots(true);
            refreshShots();
          }}
        >
          لقطات الشاشة <b>{shots.length}</b>
        </button>
        {page.groups.map(([name, n]) => (
          <button
            key={name}
            aria-pressed={!showShots && game === name}
            onClick={() => {
              setFavorite(false);
              setShowShots(false);
              setGame(name);
            }}
          >
            {name} <b>{n}</b>
          </button>
        ))}
      </div>
      {error && (
        <button role="alert" onClick={() => setError("")}>
          {error} ×
        </button>
      )}
      <div ref={viewport} className="clip-scroll">
        {showShots ? (
          filteredShots.length === 0 ? (
            <div className="panel empty">
              <Camera size={42} />
              <h2>لا توجد لقطات شاشة بعد</h2>
              <p>
                اضغط اختصار لقطة الشاشة أو زر «لقطة شاشة الآن» لحفظ الشاشة النشطة
                بصيغة PNG.
              </p>
            </div>
          ) : (
            <div
              className="shot-grid"
              style={{
                gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))`,
              }}
            >
              {filteredShots.map((item) => (
                <ScreenshotCard
                  key={item.file_path}
                  item={item}
                  open={(src, it) => setLightbox({ src, item: it })}
                  fail={fail}
                />
              ))}
            </div>
          )
        ) : (
          <>
            {!page.total && (
              <div className="panel empty">
                <Film size={42} />
                <h2>
                  {search || game || favorite
                    ? "لا توجد مقاطع مطابقة"
                    : "لا توجد مقاطع بعد"}
                </h2>
                <p>تظهر مقاطع الفيديو تلقائيًا عند إضافتها إلى مجلد الحفظ.</p>
              </div>
            )}
            <div className="relative" style={{ height: grid.getTotalSize() }}>
              {rows.map((row) => (
                <div
                  key={row.key}
                  className="clip-row"
                  style={{
                    transform: "translateY(" + row.start + "px)",
                    gridTemplateColumns:
                      "repeat(" + columns + ",minmax(0,1fr))",
                  }}
                >
                  {Array.from({ length: columns }, (_, i) => {
                    const clip =
                      page.clips[row.index * columns + i - page.offset];
                    return clip ? (
                      <Card
                        key={clip.id}
                        clip={clip}
                        play={() => setPlaying(clip)}
                        fail={fail}
                      />
                    ) : null;
                  })}
                </div>
              ))}
            </div>
          </>
        )}
      </div>
      {playing && (
        <Preview clip={playing} close={() => setPlaying(undefined)} />
      )}
      {lightbox && (
        <div
          className="lightbox"
          role="dialog"
          aria-modal="true"
          onClick={() => setLightbox(undefined)}
        >
          <div
            className="lightbox-bar"
            onClick={(e) => e.stopPropagation()}
          >
            <button onClick={() => setLightbox(undefined)} title="إغلاق">
              <X />
            </button>
            <bdi className="truncate">{lightbox.item.file_name}</bdi>
            <div className="flex items-center gap-2">
              <button
                className="export-action"
                onClick={() =>
                  void invoke("screenshot_action", {
                    path: lightbox.item.file_path,
                    action: "copy",
                  })
                }
              >
                <Copy size={15} />
                نسخ للحافظة
              </button>
              <button
                className="export-action"
                onClick={() =>
                  void invoke("screenshot_action", {
                    path: lightbox.item.file_path,
                    action: "folder",
                  })
                }
              >
                <FolderOpen size={15} />
                فتح المجلد
              </button>
            </div>
          </div>
          <img
            src={lightbox.src}
            alt={lightbox.item.file_name}
            onClick={(e) => e.stopPropagation()}
          />
        </div>
      )}
    </section>
  );
}
