// The board's design tokens live in src/index.css as CSS variables (RGB triplets, so Tailwind's
// opacity modifiers work); Tailwind maps them here. Dark follows the system, as NyPi.app does.
import typography from "@tailwindcss/typography";
import type { Config } from "tailwindcss";
import plugin from "tailwindcss/plugin";

const token = (name: string) => `rgb(var(--${name}) / <alpha-value>)`;

export default {
  content: ["./index.html", "./src/**/*.{ts,tsx}"],
  darkMode: "media",
  theme: {
    extend: {
      fontFamily: {
        // One family for the whole page: Inter for Latin and digits, the system's CJK sans for Chinese.
        sans: ['"Inter Variable"', "-apple-system", "BlinkMacSystemFont", '"PingFang SC"', '"Hiragino Sans GB"', '"Microsoft YaHei"', '"Noto Sans CJK SC"', '"Noto Sans SC"', "system-ui", "sans-serif"],
        mono: ['"SF Mono"', "ui-monospace", "Menlo", '"JetBrains Mono"', "Consolas", "monospace"],
      },
      colors: {
        canvas: token("canvas"),
        surface: token("surface"),
        sunken: token("sunken"),
        raised: token("raised"),
        ink: { DEFAULT: token("ink"), 2: token("ink-2"), 3: token("ink-3") },
        line: token("line"),
        accent: token("accent"),
        // The spark as text and tint, and as the filled dot and badge of what waits on the user.
        spark: { DEFAULT: token("spark"), fill: token("spark-fill") },
        chat: token("chat"),
        principal: token("principal"),
        worker: token("worker"),
        harness: token("harness"),
        ok: token("ok"),
        warn: token("warn"),
        err: token("err"),
        code: token("code"),
      },
      borderColor: { DEFAULT: "rgb(var(--line) / var(--line-a))" },
      // One scale for the whole page: views name a step of it, never a size of their own. Display
      // sizes are named by role in index.css (.h-page, .h-pane, .h-card, .figure).
      fontSize: {
        "2xs": ["11px", { lineHeight: "15px", letterSpacing: "0.01em" }],
        xs: ["12px", { lineHeight: "17px" }],
        sm: ["13px", { lineHeight: "19px" }],
        base: ["14px", { lineHeight: "21px" }],
        md: ["15px", { lineHeight: "24px" }],
        lg: ["16px", { lineHeight: "24px" }],
        xl: ["19px", { lineHeight: "26px" }],
        "2xl": ["22px", { lineHeight: "28px" }],
        "3xl": ["28px", { lineHeight: "34px" }],
        "4xl": ["32px", { lineHeight: "38px" }],
      },
      // Five corners: a tag (sm), a control or a well (md), a card (lg), a sheet or a dialog (xl).
      borderRadius: {
        xs: "4px",
        sm: "6px",
        md: "10px",
        lg: "14px",
        xl: "20px",
      },
      boxShadow: {
        soft: "var(--shadow-soft)",
        lift: "var(--shadow-lift)",
        float: "var(--shadow-float)",
      },
      transitionTimingFunction: { out: "cubic-bezier(0.22, 1, 0.36, 1)" },
    },
  },
  plugins: [
    typography,
    // `touch:` for a finger instead of a pointer: 16px fields (iOS zooms into smaller ones), and
    // what a mouse shows on hover always shown (`hover-none:`).
    plugin(({ addVariant }) => {
      addVariant("touch", "@media (pointer: coarse)");
      addVariant("hover-none", "@media (hover: none)");
    }),
  ],
} satisfies Config;
