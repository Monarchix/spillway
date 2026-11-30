/**
 * Primitives.
 *
 * Hand-built rather than pulled from a library: the app needs about ten
 * controls, and the material and motion rules here are specific enough that a
 * generic kit would be fought rather than used.
 */
import type { ReactNode } from "react";
import { AlertCircle, Loader2 } from "lucide-react";
import { motion, AnimatePresence } from "motion/react";

import { settle, exit as exitT, panel } from "../lib/motion";

type Variant = "primary" | "secondary" | "plain" | "danger";

const VARIANTS: Record<Variant, string> = {
  primary: "text-white",
  secondary: "",
  plain: "",
  danger: "text-white",
};

export function Button({
  children,
  onClick,
  variant = "secondary",
  disabled,
  loading,
  title,
  size = "md",
}: {
  children: ReactNode;
  onClick?: () => void;
  variant?: Variant;
  disabled?: boolean;
  loading?: boolean;
  title?: string;
  size?: "sm" | "md";
}) {
  const bg =
    variant === "primary"
      ? "var(--tint)"
      : variant === "danger"
        ? "var(--red)"
        : variant === "plain"
          ? "transparent"
          : "var(--fill)";

  return (
    <button
      type="button"
      title={title}
      onClick={onClick}
      disabled={disabled || loading}
      className={`pressable t-label inline-flex items-center justify-center gap-1.5
        ${size === "sm" ? "h-7 px-2.5" : "h-8 px-3"} rounded-[var(--r-md)]
        whitespace-nowrap disabled:opacity-40 ${VARIANTS[variant]}`}
      style={{ background: bg }}
      onMouseEnter={(e) => {
        if (disabled || loading) return;
        const el = e.currentTarget;
        el.style.background =
          variant === "primary"
            ? "var(--tint-hover)"
            : variant === "danger"
              ? "var(--red)"
              : "var(--fill-hover)";
      }}
      onMouseLeave={(e) => {
        e.currentTarget.style.background = bg;
      }}
    >
      {loading && <Loader2 size={13} className="animate-spin" aria-hidden />}
      {children}
    </button>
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
            style={{ color: "var(--red)" }}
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
      className={`w-full h-8 px-2.5 rounded-[var(--r-md)] t-body outline-none
        transition-shadow duration-150 ${mono ? "mono" : ""}`}
      style={{
        background: "var(--sunken)",
        color: "var(--fg)",
        boxShadow: "inset 0 0 0 1px var(--hairline)",
        userSelect: "text",
      }}
      onFocus={(e) => {
        e.currentTarget.style.boxShadow =
          "inset 0 0 0 1px var(--tint), 0 0 0 3px var(--tint-quiet)";
      }}
      onBlur={(e) => {
        e.currentTarget.style.boxShadow = "inset 0 0 0 1px var(--hairline)";
      }}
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
      className="flex flex-col items-center justify-center h-full gap-3 text-center px-8"
    >
      <div style={{ color: "var(--fg-tertiary)" }} aria-hidden>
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
          className="pressable t-caption shrink-0 px-1.5 py-0.5 rounded"
          style={{ color: "var(--fg-secondary)" }}
          aria-label="Dismiss"
        >
          Dismiss
        </button>
      )}
    </motion.div>
  );
}

export function Stat({
  label,
  value,
  tone,
}: {
  label: string;
  value: string;
  tone?: "amber" | "green" | "red";
}) {
  const color =
    tone === "amber"
      ? "var(--amber)"
      : tone === "green"
        ? "var(--green)"
        : tone === "red"
          ? "var(--red)"
          : "var(--fg)";
  return (
    <div className="min-w-0">
      <div className="t-caption truncate">{label}</div>
      <div className="tnum mt-0.5 truncate" style={{ color, fontSize: 19, fontWeight: 600, letterSpacing: "-0.018em" }}>
        {value}
      </div>
    </div>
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
  const map = {
    green: "var(--green)",
    red: "var(--red)",
    amber: "var(--amber)",
    neutral: "var(--fg-secondary)",
  } as const;
  const c = map[tone];
  return (
    <span
      className="t-caption inline-flex items-center gap-1.5 px-1.5 py-0.5 rounded-full whitespace-nowrap"
      style={{
        color: tone === "neutral" ? c : c,
        background:
          tone === "neutral"
            ? "var(--fill)"
            : `color-mix(in srgb, ${c} 14%, transparent)`,
      }}
    >
      {tone !== "neutral" && (
        <span className={`dot dot-${tone}`} style={{ width: 5, height: 5, boxShadow: "none" }} />
      )}
      {children}
    </span>
  );
}
