// The board's page starts here (decision D107): marks NyPi.app's window, then mounts the app.
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { BrowserRouter } from "react-router-dom";
import { App } from "./App";
import { inApp } from "./lib/media";
import "./index.css";

if (inApp) document.body.classList.add("in-app");

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <BrowserRouter>
      <App />
    </BrowserRouter>
  </StrictMode>,
);
