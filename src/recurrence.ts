// Translate between the editor's "Repeat" choices and iCalendar repeat rules
// (RRULE), e.g. "every 2 weeks on Monday and Wednesday, 10 times" <->
// "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE;COUNT=10".

export type Freq = "DAILY" | "WEEKLY" | "MONTHLY" | "YEARLY";

/** How a monthly repeat picks its day: same date, nth weekday, or last weekday. */
export type MonthlyMode = "day" | "nth" | "last";

export type Ends = "never" | "until" | "count";

export interface Repeat {
  freq: Freq;
  interval: number;
  /** Weekly only: which days, e.g. ["MO", "WE"]. */
  byDay: string[];
  monthlyMode: MonthlyMode;
  ends: Ends;
  /** Last date, "YYYY-MM-DD" (when ends = "until"). */
  until: string;
  /** Number of occurrences (when ends = "count"). */
  count: number;
}

/** iCalendar weekday codes, indexed like `Date.getDay()` (Sunday = 0). */
export const WEEKDAYS = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"];

const ORDINALS = ["first", "second", "third", "fourth", "fifth"];

/** Which week of the month a date is in (1–5), e.g. the 8th is in week 2. */
export function weekOfMonth(date: Date): number {
  return Math.ceil(date.getDate() / 7);
}

/** Whether a date falls in the last 7 days of its month. */
export function isInLastWeek(date: Date): boolean {
  const daysInMonth = new Date(date.getFullYear(), date.getMonth() + 1, 0).getDate();
  return date.getDate() + 7 > daysInMonth;
}

/** A sensible starting point when the user picks a frequency. */
export function defaultRepeat(freq: Freq, start: Date): Repeat {
  return {
    freq,
    interval: 1,
    byDay: [WEEKDAYS[start.getDay()]],
    monthlyMode: "day",
    ends: "never",
    until: "",
    count: 10,
  };
}

/** Labels for the monthly options, based on the start date. */
export function monthlyLabels(start: Date): Record<MonthlyMode, string> {
  const weekday = start.toLocaleDateString(undefined, { weekday: "long" });
  return {
    day: `on day ${start.getDate()}`,
    nth: `on the ${ORDINALS[weekOfMonth(start) - 1]} ${weekday}`,
    last: `on the last ${weekday}`,
  };
}

/** Build the RRULE for the editor's choices. */
export function buildRule(r: Repeat, start: Date): string {
  const parts = [`FREQ=${r.freq}`];
  if (r.interval > 1) parts.push(`INTERVAL=${Math.floor(r.interval)}`);
  if (r.freq === "WEEKLY") {
    const days = r.byDay.length > 0 ? r.byDay : [WEEKDAYS[start.getDay()]];
    // Keep Monday-first order, which is how people read them.
    const order = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];
    parts.push(`BYDAY=${order.filter((d) => days.includes(d)).join(",")}`);
  }
  if (r.freq === "MONTHLY" && r.monthlyMode !== "day") {
    const n = r.monthlyMode === "last" ? -1 : weekOfMonth(start);
    parts.push(`BYDAY=${n}${WEEKDAYS[start.getDay()]}`);
  }
  if (r.ends === "count") parts.push(`COUNT=${Math.max(1, Math.floor(r.count))}`);
  // A date-only UNTIL; Hodie converts it to the end of that day.
  if (r.ends === "until" && r.until) parts.push(`UNTIL=${r.until.replaceAll("-", "")}`);
  return parts.join(";");
}

/**
 * Read an RRULE back into editor choices. Returns null for rules the editor
 * can't show (e.g. imported from another calendar); those are kept as they
 * are unless the user picks a different repeat option.
 */
export function parseRule(rule: string, start: Date): Repeat | null {
  const fields = new Map<string, string>();
  for (const part of rule.replace(/^RRULE:/, "").split(";")) {
    if (!part) continue;
    const [key, value] = part.split("=");
    if (!key || value === undefined) return null;
    fields.set(key.toUpperCase(), value.toUpperCase());
  }

  const freq = fields.get("FREQ") as Freq | undefined;
  if (!freq || !["DAILY", "WEEKLY", "MONTHLY", "YEARLY"].includes(freq)) return null;
  const r = defaultRepeat(freq, start);

  for (const [key, value] of fields) {
    switch (key) {
      case "FREQ":
      case "WKST":
        break;
      case "INTERVAL":
        r.interval = Number(value);
        if (!Number.isInteger(r.interval) || r.interval < 1) return null;
        break;
      case "COUNT":
        r.ends = "count";
        r.count = Number(value);
        if (!Number.isInteger(r.count) || r.count < 1) return null;
        break;
      case "UNTIL": {
        const until = untilToDate(value);
        if (!until) return null;
        r.ends = "until";
        r.until = until;
        break;
      }
      case "BYDAY": {
        const days = value.split(",");
        if (freq === "WEEKLY" && days.every((d) => WEEKDAYS.includes(d))) {
          r.byDay = days;
        } else if (freq === "MONTHLY" && days.length === 1) {
          const match = /^(-?\d)([A-Z]{2})$/.exec(days[0]);
          if (!match || match[2] !== WEEKDAYS[start.getDay()]) return null;
          if (match[1] === "-1") r.monthlyMode = "last";
          else if (Number(match[1]) === weekOfMonth(start)) r.monthlyMode = "nth";
          else return null;
        } else {
          return null;
        }
        break;
      }
      case "BYMONTHDAY":
        if (freq !== "MONTHLY" || Number(value) !== start.getDate()) return null;
        break;
      default:
        return null; // Something the editor doesn't offer.
    }
  }
  return r;
}

/** "20261206T055959Z" or "20261205" -> local "YYYY-MM-DD". */
function untilToDate(value: string): string | null {
  let m = /^(\d{4})(\d{2})(\d{2})$/.exec(value);
  if (m) return `${m[1]}-${m[2]}-${m[3]}`;
  m = /^(\d{4})(\d{2})(\d{2})T(\d{2})(\d{2})(\d{2})(Z?)$/.exec(value);
  if (!m) return null;
  const [y, mo, d, h, mi, s] = m.slice(1, 7).map(Number);
  const date = m[7] ? new Date(Date.UTC(y, mo - 1, d, h, mi, s)) : new Date(y, mo - 1, d, h, mi, s);
  return localDate(date);
}

/** A Date's local date as "YYYY-MM-DD". */
export function localDate(date: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

/** A Date's local time as "HH:MM". */
export function localTime(date: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(date.getHours())}:${pad(date.getMinutes())}`;
}
