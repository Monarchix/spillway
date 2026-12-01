import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./styles.css";
import { applyStoredTheme } from "./lib/theme";

async function start() {
  // Demo mode (npm run demo): made-up data in a plain browser, for screenshots.
  // The check is static, so a normal build drops the demo code entirely.
  if (import.meta.env.MODE === "demo") {
    const { installDemo } = await import("./demo/mock");
    installDemo();
  }

  // Applied before first paint so the window never flashes the wrong palette.
  applyStoredTheme();

  const root = document.getElementById("root");
  if (!root) throw new Error("root element missing from index.html");

  ReactDOM.createRoot(root).render(
    <React.StrictMode>
      <App />
    </React.StrictMode>,
  );
}

void start();
