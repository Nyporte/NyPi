// Builds the board's page into crates/nypi-cli/assets/board/, which `nypi` embeds at compile time
// and serves under /assets/ (decision D107). The page's files sit flat in that folder, and the
// board's Content-Security-Policy allows only its own scripts, styles, and fonts: nothing inline.
import { fileURLToPath, URL } from "node:url";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

/** A screen's address answered with the page, as the board does. */
function pageForRoutes(req: { url?: string; headers: { accept?: string } }, _res: unknown, next: () => void) {
  const url = req.url ?? "/";
  if (req.headers.accept?.includes("text/html") && !url.startsWith("/assets/") && !url.startsWith("/api/")) req.url = "/assets/";
  next();
}

export default defineConfig({
  plugins: [
    react(),
    {
      // In `npm run dev`, a screen's address (`/trace/…`) is outside the `/assets/` base: serve the
      // page for it, as the board does, and let the router read the address.
      name: "board-dev-routes",
      configureServer(server) {
        server.middlewares.use(pageForRoutes);
      },
      // `vite preview` of a production build (for measuring what NyPi.app runs), the same way.
      configurePreviewServer(server) {
        server.middlewares.use(pageForRoutes);
      },
    },
  ],
  base: "/assets/",
  publicDir: "static",
  resolve: { alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) } },
  build: {
    outDir: "../nypi-cli/assets/board",
    emptyOutDir: true,
    assetsDir: "",
    // An inlined asset would be a data: URL the policy does not allow for fonts.
    assetsInlineLimit: 0,
    cssCodeSplit: false,
    sourcemap: false,
    chunkSizeWarningLimit: 1500,
  },
  // `npm run dev` against a running board: NYPI_BOARD=http://127.0.0.1:<port> and NYPI_BOARD_TOKEN
  // (the token in the board's link) put the board's API behind Vite, with its cookie added here.
  preview: {
    proxy: {
      "/api": {
        target: process.env.NYPI_BOARD ?? "http://127.0.0.1:7878",
        changeOrigin: true,
        headers: process.env.NYPI_BOARD_TOKEN ? { cookie: `nypi_board=${process.env.NYPI_BOARD_TOKEN}` } : {},
      },
    },
  },
  server: {
    proxy: {
      "/api": {
        target: process.env.NYPI_BOARD ?? "http://127.0.0.1:7878",
        changeOrigin: true,
        headers: process.env.NYPI_BOARD_TOKEN ? { cookie: `nypi_board=${process.env.NYPI_BOARD_TOKEN}` } : {},
      },
    },
  },
  test: { environment: "node", include: ["src/**/*.test.ts"] },
});
