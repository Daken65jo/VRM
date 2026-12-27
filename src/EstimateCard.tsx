import { MemoryStick, HardDrive, ChartNoAxesColumn, Info } from "lucide-react";
import { size, type Estimate, type Config } from "./model";
export function EstimateCard({ value, c }: { value?: Estimate; c: Config }) {
  const ram = value?.mode === "Ram";
  const Icon = ram ? MemoryStick : HardDrive;
  return (
    <section className="estimate panel">
      <h2>
        <ChartNoAxesColumn />
        حجم اللقطة المتوقع
      </h2>
      <div className="relative py-7 text-center">
        <strong dir="ltr">{value ? size(value.bytes) : "…"}</strong>
        <p dir="ltr">{value && size(value.low) + " – " + size(value.high)}</p>
      </div>
      <div className="bars" aria-hidden>
        {Array.from({ length: 52 }, (_, i) => (
          <i
            key={i}
            style={{
              height:
                12 +
                Math.sin(i * 0.31) ** 2 * 35 +
                Math.sin(i * 1.87) ** 2 * 48 +
                "%",
              opacity: 0.26 + 0.72 * (1 - i / 60),
            }}
          />
        ))}
      </div>
      <div className="flex justify-between mt-3">
        <span>مدة اللقطة</span>
        <b>{c.preset ?? c.custom_minutes} د</b>
      </div>
      <div className="flex justify-between mt-3">
        <span>نطاق التقدير</span>
        <b dir="ltr">±18%</b>
      </div>
      <hr />
      <h2>
        <Icon />
        ذاكرة التخزين المؤقت
      </h2>
      <div className="mode">
        {ram ? "ذاكرة الوصول العشوائي" : "مقاطع على القرص"}{" "}
        <b dir="ltr">{ram ? "RAM" : "DISK"}</b>
      </div>
      <p>
        {ram
          ? "تُحفظ آخر خمس دقائق أو أقل في الذاكرة."
          : "تُخزَّن اللقطات الأطول من خمس دقائق على القرص لتقليل استهلاك الذاكرة."}
      </p>
      <hr />
      <p className="flex gap-2">
        <Info size={16} />
        يشمل التقدير ثلاثة مسارات صوتية، وقد يختلف الحجم حسب حركة المشهد.
      </p>
    </section>
  );
}
