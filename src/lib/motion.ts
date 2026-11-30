/**
 * Motion vocabulary.
 *
 * Springs rather than fixed-duration curves, because a spring animates from
 * wherever the element currently *is* — which is what makes an interrupted
 * animation continue instead of jumping. Nothing here locks out input.
 *
 * Two parameters only, matching how Apple exposes them: bounce (overshoot) and
 * duration (how quickly it reaches the target — not a fixed runtime; a spring
 * has none).
 */
import type { Transition, Variants } from "motion/react";

/** Default for anything that is not momentum-driven: settles, never overshoots. */
export const settle: Transition = {
  type: "spring",
  bounce: 0,
  duration: 0.38,
};

/** Snappier settle for small, frequent changes — chips, toggles, badges. */
export const snap: Transition = {
  type: "spring",
  bounce: 0,
  duration: 0.26,
};

/**
 * Reserved for motion the user physically initiated. Overshoot on something
 * that merely appeared reads as decoration; overshoot after a flick reads as
 * physics.
 */
export const momentum: Transition = {
  type: "spring",
  bounce: 0.28,
  duration: 0.42,
};

/** Sheets and drawers: a little give, matching Apple's drawer values. */
export const sheet: Transition = {
  type: "spring",
  bounce: 0.2,
  duration: 0.34,
};

/** Exits run shorter than entrances so dismissal feels responsive. */
export const exit: Transition = {
  type: "spring",
  bounce: 0,
  duration: 0.24,
};

/**
 * Rows and cards arriving in a list.
 *
 * Enter and exit travel the same axis — something that arrives from below must
 * leave downward, or the space stops making sense.
 */
export const listItem: Variants = {
  hidden: { opacity: 0, y: 8 },
  visible: { opacity: 1, y: 0, transition: settle },
  exit: { opacity: 0, y: 8, transition: exit },
};

/** Panels that materialize: blur and scale move together, so it reads as a
 *  surface arriving rather than a rectangle fading up. */
export const panel: Variants = {
  hidden: { opacity: 0, scale: 0.98, filter: "blur(4px)" },
  visible: {
    opacity: 1,
    scale: 1,
    filter: "blur(0px)",
    transition: settle,
  },
  exit: { opacity: 0, scale: 0.98, filter: "blur(4px)", transition: exit },
};

/**
 * Stagger for a group. Kept to 24ms — beyond about 50ms per item a list of any
 * length starts to feel like it is loading rather than appearing.
 */
export const stagger = (index: number, step = 0.024): Transition => ({
  ...settle,
  delay: Math.min(index * step, 0.2),
});

/** True when the user has asked the system to reduce motion. */
export function prefersReducedMotion(): boolean {
  return (
    typeof window !== "undefined" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}
