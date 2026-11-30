// The board's page starts here (decision D107): marks NyPi.app's window, then mounts the app.
import { Profiler, StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { BrowserRouter } from "react-router-dom";
import { App } from "./App";
import { exposeStore, recordCommit } from "./lib/devProbe";
import { inApp } from "./lib/media";
import "./index.css";

if (inApp) document.body.classList.add("in-app");

// Out of sight, every animation rests (index.css, `html[data-hidden]`).
const markHidden = () => document.documentElement.toggleAttribute("data-hidden", document.hidden);
document.addEventListener("visibilitychange", markHidden);
markHidden();

const app = (
  <BrowserRouter>
    <App />
  </BrowserRouter>
);

// While developing, commits are timed and the store is reachable from the console (lib/devProbe).
// A production build has neither: `import.meta.env.DEV` is false there, so the Profiler and the
// probe are left out of the bundle, not only idle.
if (import.meta.env.DEV) exposeStore();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    {import.meta.env.DEV ? (
      <Profiler id="board" onRender={recordCommit}>
        {app}
      </Profiler>
    ) : (
      app
    )}
  </StrictMode>,
);
