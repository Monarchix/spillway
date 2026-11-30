import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./styles.css";
import { applyStoredTheme } from "./lib/theme";

// Applied before first paint so the window never flashes the wrong palette.
applyStoredTheme();

const root = document.getElementById("root");
if (!root) throw new Error("root element missing from index.html");

ReactDOM.createRoot(root).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
