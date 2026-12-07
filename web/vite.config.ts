import path from "node:path";
import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({
  resolve: { alias: { "@": path.resolve(__dirname, "src") } },
  plugins: [react(), tailwindcss()],
  server: {
    // 多会话并行开发：PORT 由启动器分配（5173 被占时换口），未设时保持默认
    port: process.env.PORT ? Number(process.env.PORT) : 5173,
    proxy: {
      // 后端端口可用 UTOPIA_DEV_API 覆盖（默认 1516，与 .env 的 UTOPIA_BIND_ADDR 一致）
      "/api": process.env.UTOPIA_DEV_API ?? "http://127.0.0.1:1516",
    },
  },
  test: {
    // 纯逻辑单测，不起 DOM：queryDefaults 那张表、事件失效的合并
    include: ["src/**/*.test.ts"],
    environment: "node",
    // vitest 5 默认连 process.hrtime 一起伪造，而它自己的钩子超时记账也用 hrtime：
    // 只要 beforeEach 装假定时器、afterEach 还原，afterEach 就会当场报 Hook timed out。
    // nextTick / queueMicrotask 本来就不在默认伪造名单里，这里只多摘掉 hrtime，
    // Date、performance、setImmediate 等照旧伪造，单测语义不变。
    fakeTimers: { toNotFake: ["hrtime", "nextTick", "queueMicrotask"] },
  },
});