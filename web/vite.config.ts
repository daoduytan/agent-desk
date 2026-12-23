import fs from "node:fs";
import path from "node:path";
import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";

function stampServiceWorkerVersion(): Plugin {
  return {
    name: "stamp-sw-cache-version",
    closeBundle() {
      const swPath = path.resolve(process.cwd(), "dist", "sw.js");
      if (!fs.existsSync(swPath)) return;
      const version = `v${Date.now().toString(36)}`;
      const content = fs.readFileSync(swPath, "utf8");
      const stamped = content.replace("/*__VITE_CACHE_VERSION__*/", version);
      fs.writeFileSync(swPath, stamped, "utf8");
    },
  };
}

export default defineConfig({
  plugins: [react(), stampServiceWorkerVersion()],
  server: {
    host: "0.0.0.0",
    port: 5173,
    proxy: {
      "/api": {
        target: "http://127.0.0.1:7420",
        changeOrigin: true,
      },
      "/ws": {
        target: "http://127.0.0.1:7420",
        ws: true,
        changeOrigin: true,
      },
    },
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
  },
});
