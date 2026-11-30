import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  // Tauri expects a fixed port and fails if it is already taken, rather than
  // silently serving the app somewhere the webview is not looking.
  server: { port: 1420, strictPort: true },
  build: { target: "chrome120", sourcemap: false },
  clearScreen: false,
});
