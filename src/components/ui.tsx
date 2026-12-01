/**
 * Primitives.
 *
 * Hand-built rather than pulled from a library: the app needs about ten
 * controls, and the material and motion rules here are specific enough that a
 * generic kit would be fought rather than used.
 */
import type { ReactNode } from "react";
import { AlertCircle, AlertTriangle, CheckCircle2, Info, Loader2, Search, X } from "lucide-react";
import { motion, AnimatePresence } from "motion/react";

import { settle, exit as exitT, panel } from "../lib/motion";

type Variant = "primary" | "secondary" | "plain" | "danger" | "link";

const VARIANT_CLASS: Record<Variant, string> = {
  primary: "btn-primary",
  secondary: "btn",
  plain: "btn-plain",
  danger: "btn-danger",
  link: "btn-link",
};

/**
 * Text buttons carry words, not icons: the label already says what happens.
 * An icon goes in only when the button has no words (pass `label` for its
 * accessible name and tooltip).
 */
export function Button({
  children,
  onClick,
  variant = "secondary",
  disabled,
  loading,
  title,
  label,
  size = "md",
}: {
  children: ReactNode;
  onClick?: () => void;
  variant?: Variant;
  disabled?: boolean;
  loading?: boolean;
  title?: string;
  /** Accessible name for an icon-only button; also its tooltip. */
  label?: string;
  size?: "sm" | "md";
}) {
  const iconOnly = label !== undefined;
  const box = iconOnly
    ? size === "sm"
      ? "h-7 w-7"
      : "h-8 w-8"
    : size === "sm"
      ? "h-7 px-2.5"
      : "h-8 px-3";
  return (
    <button
      type="button"
      title={title ?? label}
      aria-label={label}
      onClick={onClick}
      disabled={disabled || loading}
      className={`pressable t-label inline-flex items-center justify-center gap-1.5 shrink-0
        ${box} rounded-[var(--r-md)] whitespace-nowrap disabled:opacity-40 ${VARIANT_CLASS[variant]}`}
    >
      {loading && <Loader2 size={13} className="animate-spin" aria-hidden />}
      {children}
    </button>
  );
}

/**
 * The frame every screen shares: a title row that stays put (title, one line
 * of status under it, actions on the right) over a body that scrolls. Same
 * padding and the same content width everywhere, so switching screens never
 * moves the title.
 */
export function Page({
  title,
  meta,
  actions,
  children,
  scroll = true,
  footer,
}: {
  title: string;
  meta?: ReactNode;
  actions?: ReactNode;
  children: ReactNode;
  /** False when the body manages its own scrolling (lists with a log below). */
  scroll?: boolean;
  footer?: ReactNode;
}) {
  return (
    <div className="flex-1 min-h-0 flex flex-col">
      <header className="shrink-0 px-6 pt-4 pb-3" data-tauri-drag-region>
        <div className="mx-auto max-w-[1080px] flex items-end justify-between gap-4">
          <div className="min-w-0">
            <h1 className="t-display truncate">{title}</h1>
            {meta && <div className="t-caption tnum mt-1 flex items-center gap-1.5 min-w-0">{meta}</div>}
          </div>
          {actions && <div className="flex items-center gap-1.5 shrink-0 pb-0.5">{actions}</div>}
        </div>
      </header>
      <div className={`flex-1 min-h-0 px-6 ${scroll ? "overflow-auto scroll-fade-top" : "flex flex-col"}`}>
        <div className={`mx-auto max-w-[1080px] w-full ${scroll ? "pt-2 pb-8" : "flex-1 min-h-0 flex flex-col pt-2 pb-4"}`}>
          {children}
        </div>
      </div>
      {footer && (
        <div className="shrink-0 px-6 pb-4">
          <div className="mx-auto max-w-[1080px]">{footer}</div>
        </div>
      )}
    </div>
  );
}

/** Pieces of a status line joined by thin dots. */
export function Meta({ items }: { items: (ReactNode | null | false | undefined)[] }) {
  const shown = items.filter((x) => x !== null && x !== false && x !== undefined && x !== "");
  return (
    <span className="flex items-center gap-1.5 min-w-0 flex-wrap">
      {shown.map((x, i) => (
        <span key={i} className="flex items-center gap-1.5 whitespace-nowrap">
          {i > 0 && <span aria-hidden style={{ color: "var(--fg-tertiary)" }}>·</span>}
          {x}
        </span>
      ))}
    </span>
  );
}

export function Card({
  children,
  className = "",
  pad = true,
}: {
  children: ReactNode;
  className?: string;
  pad?: boolean;
}) {
  return (
    <motion.div
      variants={panel}
      initial="hidden"
      animate="visible"
      className={`card ${pad ? "p-3.5" : ""} ${className}`}
    >
      {children}
    </motion.div>
  );
}

export function Field({
  label,
  hint,
  error,
  children,
}: {
  label: string;
  hint?: string;
  error?: string;
  children: ReactNode;
}) {
  return (
    <label className="block">
      {/* A real label, not a placeholder — placeholders vanish exactly when
          the user needs them. */}
      <span className="t-label block mb-1.5">{label}</span>
      {children}
      {/* Helper text persists; the error replaces it, next to the field. */}
      <AnimatePresence mode="wait" initial={false}>
        {error ? (
          <motion.span
            key="err"
            role="alert"
            initial={{ opacity: 0, y: -3 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, transition: exitT }}
            transition={settle}
            className="t-caption mt-1.5 block"
            style={{ color: "var(--red-text)" }}
          >
            {error}
          </motion.span>
        ) : hint ? (
          <span key="hint" className="t-caption mt-1.5 block">
            {hint}
          </span>
        ) : null}
      </AnimatePresence>
    </label>
  );
}

export function Input({
  value,
  onChange,
  placeholder,
  type = "text",
  mono,
  onEnter,
}: {
  value: string;
  onChange: (v: string) => void;
  placeholder?: string;
  type?: string;
  mono?: boolean;
  onEnter?: () => void;
}) {
  return (
    <input
      type={type}
      value={value}
      placeholder={placeholder}
      onChange={(e) => onChange(e.target.value)}
      onKeyDown={(e) => e.key === "Enter" && onEnter?.()}
      spellCheck={false}
      className={`field w-full h-8 px-2.5 rounded-[var(--r-md)] t-body ${mono ? "mono" : ""}`}
    />
  );
}

/**
 * Determinate by default. An indeterminate spinner on a transfer that takes
 * hours tells the user nothing they can act on.
 */
export function Progress({
  value,
  tone = "tint",
}: {
  value: number;
  tone?: "tint" | "amber" | "green";
}) {
  const color =
    tone === "amber" ? "var(--amber)" : tone === "green" ? "var(--green)" : "var(--tint)";
  return (
    <div
      className="h-1.5 w-full rounded-full overflow-hidden"
      style={{ background: "var(--fill)" }}
      role="progressbar"
      aria-valuenow={Math.round(value)}
      aria-valuemin={0}
      aria-valuemax={100}
    >
      {/* Springs the width so a jump in progress glides rather than snapping. */}
      <motion.div
        className="h-full rounded-full"
        style={{ background: color }}
        initial={false}
        animate={{ width: `${value}%` }}
        transition={settle}
      />
    </div>
  );
}

export function EmptyState({
  icon,
  title,
  body,
  action,
}: {
  icon: ReactNode;
  title: string;
  body: string;
  action?: ReactNode;
}) {
  return (
    <motion.div
      variants={panel}
      initial="hidden"
      animate="visible"
      className="flex-1 min-h-0 flex flex-col items-center justify-center gap-3 text-center px-8 pb-10"
    >
      <div
        className="grid place-items-center w-14 h-14 rounded-[var(--r-xl)]"
        style={{ color: "var(--tint)", background: "var(--tint-quiet)" }}
        aria-hidden
      >
        {icon}
      </div>
      <div>
        <p className="t-title">{title}</p>
        <p className="t-body mt-1 max-w-sm" style={{ color: "var(--fg-secondary)" }}>
          {body}
        </p>
      </div>
      {action}
    </motion.div>
  );
}

/** role=alert so failures are announced, not merely tinted. */
export function ErrorBanner({
  message,
  onDismiss,
}: {
  message: string;
  onDismiss?: () => void;
}) {
  return (
    <motion.div
      role="alert"
      initial={{ opacity: 0, y: -6 }}
      animate={{ opacity: 1, y: 0 }}
      exit={{ opacity: 0, y: -6, transition: exitT }}
      transition={settle}
      className="flex items-start gap-2 rounded-[var(--r-md)] px-3 py-2.5 t-body"
      style={{
        background: "color-mix(in srgb, var(--red) 10%, var(--raised))",
        boxShadow: "inset 0 0 0 1px color-mix(in srgb, var(--red) 30%, transparent)",
      }}
    >
      <AlertCircle
        size={15}
        className="mt-0.5 shrink-0"
        style={{ color: "var(--red)" }}
        aria-hidden
      />
      {/* Multi-line failure lists keep their breaks and stay copyable. */}
      <span className="flex-1 selectable whitespace-pre-wrap break-words max-h-36 overflow-auto">
        {message}
      </span>
      {onDismiss && (
        <button
          onClick={onDismiss}
          className="pressable btn-plain t-caption shrink-0 px-1.5 py-0.5 rounded"
        >
          Dismiss
        </button>
      )}
    </motion.div>
  );
}

export function Skeleton({ className = "" }: { className?: string }) {
  return <div className={`skeleton ${className}`} />;
}

/** A small status pill. Text carries the meaning; colour only reinforces it. */
export function Pill({
  tone,
  children,
}: {
  tone: "green" | "red" | "amber" | "neutral";
  children: ReactNode;
}) {
  return (
    <span
      className="t-caption inline-flex items-center gap-1.5 px-1.5 py-0.5 rounded-full whitespace-nowrap"
      style={{
        // The text uses the darker tone so it stays readable at 11px; the
        // wash behind it keeps the bright one.
        color: tone === "neutral" ? "var(--fg-secondary)" : `var(--${tone}-text)`,
        background:
          tone === "neutral"
            ? "var(--fill)"
            : `color-mix(in srgb, var(--${tone}) 14%, transparent)`,
      }}
    >
      {tone !== "neutral" && (
        <span className={`dot dot-${tone}`} style={{ width: 5, height: 5, boxShadow: "none" }} />
      )}
      {children}
    </span>
  );
}

/** The search box the list screens share. Esc clears it. */
export function SearchField({
  value,
  onChange,
  placeholder,
  label,
}: {
  value: string;
  onChange: (v: string) => void;
  placeholder: string;
  label: string;
}) {
  return (
    <div className="relative flex-1 min-w-[120px] max-w-[280px]">
      <Search
        size={13}
        className="absolute left-2 top-1/2 -translate-y-1/2 pointer-events-none"
        style={{ color: "var(--fg-tertiary)" }}
        aria-hidden
      />
      <input
        value={value}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={(e) => e.key === "Escape" && onChange("")}
        placeholder={placeholder}
        aria-label={label}
        spellCheck={false}
        className="field w-full h-7 pl-7 pr-2.5 rounded-[var(--r-md)] t-body"
      />
    </div>
  );
}

const NOTICE = {
  green: { icon: CheckCircle2, color: "var(--green)" },
  amber: { icon: AlertTriangle, color: "var(--amber)" },
  red: { icon: AlertCircle, color: "var(--red)" },
  tint: { icon: Info, color: "var(--tint)" },
} as const;

/**
 * Something the app wants you to know or decide, inline with the page: an
 * outcome icon (so the tone does not rest on colour), a title, one or two
 * lines of why, and its buttons on the right.
 */
export function Notice({
  tone,
  title,
  children,
  actions,
  onDismiss,
}: {
  tone: keyof typeof NOTICE;
  title: ReactNode;
  children?: ReactNode;
  actions?: ReactNode;
  onDismiss?: () => void;
}) {
  const { icon: Icon, color } = NOTICE[tone];
  return (
    <motion.div
      variants={panel}
      initial="hidden"
      animate="visible"
      role={tone === "red" ? "alert" : "status"}
      className="card shrink-0 flex items-start gap-2.5 px-3.5 py-3"
    >
      <Icon size={16} className="mt-px shrink-0" style={{ color }} aria-hidden />
      <div className="min-w-0 flex-1">
        <div className="t-label">{title}</div>
        {children && <div className="t-caption mt-0.5">{children}</div>}
      </div>
      {actions && <div className="flex items-center gap-1.5 shrink-0">{actions}</div>}
      {onDismiss && (
        <Button variant="plain" size="sm" label="Dismiss" onClick={onDismiss}>
          <X size={13} aria-hidden />
        </Button>
      )}
    </motion.div>
  );
}
