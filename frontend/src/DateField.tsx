// A payment date: typed into the field (2026-12-07, or 12/07/2026) or picked from a
// calendar that offers only weekdays from `min` to `max`, as the Bank pays only on
// weekdays (common::dates). The Broker checks it again either way.
import { useEffect, useId, useState } from "react";

const MONTHS = [
  "January",
  "February",
  "March",
  "April",
  "May",
  "June",
  "July",
  "August",
  "September",
  "October",
  "November",
  "December",
];
const DAYS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/** "2026-12-07" → a UTC date (so no time zone moves it), or null. */
function parseIso(s: string): Date | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(s.trim());
  if (!m) return null;
  const d = new Date(Date.UTC(+m[1], +m[2] - 1, +m[3]));
  return d.getUTCMonth() === +m[2] - 1 ? d : null;
}

/** What someone typed: 2026-12-07, 12/07/2026 or 12/7/2026 → "2026-12-07", or null. */
export function typedDate(s: string): string | null {
  const t = s.trim();
  const us = /^(\d{1,2})\/(\d{1,2})\/(\d{4})$/.exec(t);
  const iso = us ? `${us[3]}-${us[1].padStart(2, "0")}-${us[2].padStart(2, "0")}` : t;
  return parseIso(iso) ? iso : null;
}

const iso = (d: Date) => d.toISOString().slice(0, 10);
const weekend = (d: Date) => d.getUTCDay() === 0 || d.getUTCDay() === 6;

/** Why `value` can't be picked, or null if it can. */
export function dateProblem(value: string, min: string, max: string): string | null {
  const d = parseIso(value);
  if (!d) return "Enter a date as YYYY-MM-DD or MM/DD/YYYY.";
  if (weekend(d)) return "Payments go on weekdays: pick a Monday to Friday.";
  if (value < min) return `The earliest date is ${min}.`;
  if (value > max) return `The latest date is ${max}.`;
  return null;
}

export function DateField({
  label,
  hint,
  value,
  min,
  max,
  onChange,
}: {
  label: string;
  hint?: string;
  value: string;
  min: string;
  max: string;
  onChange: (iso: string) => void;
}) {
  const [text, setText] = useState(value);
  const [open, setOpen] = useState(false);
  const shown = parseIso(value) ?? parseIso(min) ?? new Date();
  const [month, setMonth] = useState({ y: shown.getUTCFullYear(), m: shown.getUTCMonth() });
  const id = useId();
  useEffect(() => setText(value), [value]);

  const typed = (s: string) => {
    setText(s);
    const d = typedDate(s);
    if (d) onChange(d);
  };
  const problem = text && dateProblem(typedDate(text) ?? text, min, max);

  // The month's days, Monday first, padded to whole weeks.
  const first = new Date(Date.UTC(month.y, month.m, 1));
  const lead = (first.getUTCDay() + 6) % 7;
  const count = new Date(Date.UTC(month.y, month.m + 1, 0)).getUTCDate();
  const cells: (Date | null)[] = [
    ...Array.from({ length: lead }, () => null),
    ...Array.from({ length: count }, (_, i) => new Date(Date.UTC(month.y, month.m, i + 1))),
  ];
  while (cells.length % 7) cells.push(null);
  const weeks = Array.from({ length: cells.length / 7 }, (_, w) => cells.slice(w * 7, w * 7 + 7));
  const step = (by: number) =>
    setMonth(({ y, m }) => ({ y: y + Math.floor((m + by) / 12), m: (((m + by) % 12) + 12) % 12 }));

  return (
    <div className="date-field">
      <label htmlFor={id}>
        {label} {hint && <span className="hint">{hint}</span>}
      </label>
      <div className="date-input">
        <input
          id={id}
          value={text}
          onChange={(e) => typed(e.target.value)}
          placeholder="YYYY-MM-DD"
          inputMode="numeric"
          aria-invalid={problem ? true : undefined}
          aria-describedby={problem ? `${id}-problem` : undefined}
          required
        />
        <button
          type="button"
          className="secondary"
          aria-label="Choose a date"
          aria-expanded={open}
          onClick={() => {
            const d = parseIso(value);
            if (d) setMonth({ y: d.getUTCFullYear(), m: d.getUTCMonth() });
            setOpen((o) => !o);
          }}
        >
          📅
        </button>
      </div>
      {problem && (
        <p className="field-error" id={`${id}-problem`}>
          {problem}
        </p>
      )}
      {open && (
        <div className="calendar" role="dialog" aria-label="Calendar">
          <div className="calendar-head">
            <button type="button" className="secondary" aria-label="Previous month" onClick={() => step(-1)}>
              ‹
            </button>
            <strong>
              {MONTHS[month.m]} {month.y}
            </strong>
            <button type="button" className="secondary" aria-label="Next month" onClick={() => step(1)}>
              ›
            </button>
          </div>
          <table>
            <thead>
              <tr>
                {DAYS.map((d) => (
                  <th key={d} scope="col">
                    {d}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {weeks.map((w, i) => (
                <tr key={i}>
                  {w.map((d, j) =>
                    d ? (
                      <td key={j}>
                        <button
                          type="button"
                          disabled={weekend(d) || iso(d) < min || iso(d) > max}
                          aria-pressed={iso(d) === value}
                          aria-label={iso(d)}
                          onClick={() => {
                            onChange(iso(d));
                            setOpen(false);
                          }}
                        >
                          {d.getUTCDate()}
                        </button>
                      </td>
                    ) : (
                      <td key={j} />
                    ),
                  )}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
