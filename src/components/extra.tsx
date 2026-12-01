/**
 * Form controls and layout pieces several screens share.
 */
import type { ReactNode } from "react";

/**
 * A labelled on/off switch, with room for the reason it exists. The whole row
 * is the control, so the label is as easy to hit as the switch.
 */
export function Toggle({
  label,
  hint,
  checked,
  onChange,
}: {
  label: string;
  hint?: string;
  checked: boolean;
  onChange: (v: boolean) => void;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      onClick={() => onChange(!checked)}
      className="flex items-start gap-3 w-full text-left rounded-[var(--r-sm)]"
    >
      <span className="min-w-0 flex-1">
        <span className="t-body block" style={{ fontWeight: 500 }}>
          {label}
        </span>
        {hint && <span className="t-caption block mt-0.5 max-w-[620px]">{hint}</span>}
      </span>
      <span className="switch mt-0.5" aria-checked={checked} aria-hidden />
    </button>
  );
}

/** One of a few mutually exclusive options, shown side by side. */
export function Choice({
  active,
  onClick,
  title,
  body,
}: {
  active: boolean;
  onClick: () => void;
  title: string;
  body: string;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-pressed={active}
      className="pressable flex-1 min-w-0 text-left rounded-[var(--r-md)] px-3 py-2.5 transition-colors duration-150"
      style={{
        boxShadow: active ? "inset 0 0 0 1.5px var(--tint)" : "inset 0 0 0 1px var(--hairline)",
        background: active ? "var(--tint-quiet)" : "transparent",
      }}
    >
      <div className="t-label" style={{ color: active ? "var(--tint)" : "var(--fg)" }}>
        {title}
      </div>
      <div className="t-caption">{body}</div>
    </button>
  );
}

/** A drawn select: the same field as an input, with its own chevron. */
export function Select({
  value,
  onChange,
  options,
  label,
  size = "md",
  className = "",
}: {
  value: string;
  onChange: (v: string) => void;
  options: { value: string; label: string }[];
  label: string;
  size?: "sm" | "md";
  className?: string;
}) {
  return (
    <select
      value={value}
      onChange={(e) => onChange(e.target.value)}
      aria-label={label}
      className={`field select ${size === "sm" ? "h-7 t-caption" : "h-8 t-label"} pl-2.5 rounded-[var(--r-md)] ${className}`}
      style={size === "sm" ? { color: "var(--fg)" } : undefined}
    >
      {options.map((o) => (
        <option key={o.value} value={o.value}>
          {o.label}
        </option>
      ))}
    </select>
  );
}

export function Slider({
  label,
  value,
  min,
  max,
  step = 1,
  format,
  onChange,
}: {
  label: string;
  value: number;
  min: number;
  max: number;
  step?: number;
  /** How the current value reads. Defaults to the bare number. */
  format?: (v: number) => string;
  onChange: (v: number) => void;
}) {
  return (
    <label className="block">
      <span className="flex items-center justify-between mb-2">
        <span className="t-label">{label}</span>
        <span className="tnum t-label px-1.5 rounded" style={{ background: "var(--fill)" }}>
          {format ? format(value) : value}
        </span>
      </span>
      <input
        type="range"
        min={min}
        max={max}
        step={step}
        value={value}
        onChange={(e) => onChange(Number(e.target.value))}
        className="w-full block"
      />
    </label>
  );
}

/** A settings section: title and one line of why, then its rows. */
export function Section({
  id,
  title,
  body,
  children,
}: {
  id?: string;
  title: string;
  body?: string;
  children: ReactNode;
}) {
  return (
    <section id={id} className="scroll-mt-2">
      <div className="mb-2 px-1">
        <h2 className="t-title">{title}</h2>
        {body && <p className="t-caption mt-0.5">{body}</p>}
      </div>
      <div className="card p-4 grid gap-4">{children}</div>
    </section>
  );
}

/** A named group inside a section's card. */
export function Group({ title, body, children }: { title: string; body?: string; children: ReactNode }) {
  return (
    <div className="grid gap-3">
      <div>
        <h3 className="t-body" style={{ fontWeight: 600 }}>
          {title}
        </h3>
        {body && <p className="t-caption mt-0.5 max-w-[620px]">{body}</p>}
      </div>
      {children}
    </div>
  );
}

/** A hairline between groups inside a card. */
export function Divider() {
  return <div className="h-px -mx-4" style={{ background: "var(--hairline)" }} />;
}

/**
 * Inline figures: "43.2 GB of 86.4 GB · 91 MB/s · 8m left". One line of real
 * numbers instead of a row of big-number tiles.
 */
export function Figure({ value, label, tone }: { value: ReactNode; label?: string; tone?: "amber" | "green" | "red" }) {
  return (
    <span className="whitespace-nowrap">
      <span className="tnum" style={{ color: tone ? `var(--${tone}-text)` : "var(--fg)", fontWeight: 600 }}>
        {value}
      </span>
      {label && <span style={{ color: "var(--fg-secondary)" }}> {label}</span>}
    </span>
  );
}
