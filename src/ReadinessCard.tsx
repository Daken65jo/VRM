import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  CheckCircle2,
  RefreshCw,
  ShieldCheck,
  XCircle,
} from "lucide-react";

type ReadinessItem = {
  id: string;
  label: string;
  ok: boolean;
  detail: string;
};

export function ReadinessCard() {
  const [items, setItems] = useState<ReadinessItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");

  const check = useCallback(() => {
    setLoading(true);
    setError("");
    invoke<ReadinessItem[]>("readiness_check")
      .then((res) => {
        setItems(res);
        setLoading(false);
      })
      .catch((e) => {
        setError(String(e));
        setLoading(false);
      });
  }, []);

  useEffect(() => {
    check();
  }, [check]);

  const allOk = items.length > 0 && items.every((i) => i.ok);

  return (
    <section className="panel grid gap-4">
      <h2>
        <ShieldCheck />
        فحص الجاهزية
        <small className={allOk ? "ready" : ""}>
          {loading
            ? "جارٍ الفحص…"
            : allOk
              ? "النظام جاهز بالكامل"
              : "توجد ملاحظات"}
        </small>
        <button
          className="ms-2"
          title="إعادة فحص الجاهزية"
          aria-label="إعادة فحص الجاهزية"
          disabled={loading}
          onClick={check}
        >
          <RefreshCw size={16} />
        </button>
      </h2>
      {error && <p role="alert">{error}</p>}
      <div className="readiness-list">
        {items.map((item) => (
          <div
            key={item.id}
            className={"readiness-item " + (item.ok ? "ok" : "warn")}
          >
            {item.ok ? <CheckCircle2 size={18} /> : <XCircle size={18} />}
            <div className="min-w-0">
              <strong>{item.label}</strong>
              <p>{item.detail}</p>
            </div>
          </div>
        ))}
      </div>
    </section>
  );
}
