// The board's design tokens live in src/index.css as CSS variables (RGB triplets, so Tailwind's
// opacity modifiers work); Tailwind maps them here. Dark follows the system, as NyPi.app does.
import typography from "@tailwindcss/typography";
import type { Config } from "tailwindcss";

const token = (name: string) => `rgb(var(--${name}) / <alpha-value>)`;

export default {
  content: ["./index.html", "./src/**/*.{ts,tsx}"],
  darkMode: "media",
  theme: {
    extend: {
      fontFamily: {
        sans: ['"Inter Variable"', "-apple-system", "BlinkMacSystemFont", '"PingFang SC"', '"Hiragino Sans GB"', '"Noto Sans CJK SC"', "system-ui", "sans-serif"],
        serif: ['"Newsreader Variable"', '"Iowan Old Style"', '"PingFang SC"', '"Noto Serif CJK SC"', "Georgia", "serif"],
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
        spark: token("spark"),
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
      fontSize: {
        "2xs": ["11px", { lineHeight: "15px", letterSpacing: "0.01em" }],
        xs: ["12px", { lineHeight: "17px" }],
        sm: ["13px", { lineHeight: "19px" }],
        base: ["14px", { lineHeight: "21px" }],
        md: ["15px", { lineHeight: "23px" }],
      },
      boxShadow: {
        soft: "var(--shadow-soft)",
        lift: "var(--shadow-lift)",
        float: "var(--shadow-float)",
      },
      transitionTimingFunction: { out: "cubic-bezier(0.22, 1, 0.36, 1)" },
    },
  },
  plugins: [typography],
} satisfies Config;
