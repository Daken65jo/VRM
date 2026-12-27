import { defineConfig } from "vite";
import tailwindcss from "@tailwindcss/vite";
export default defineConfig({
  plugins: [
    tailwindcss(),
    {
      name: "lucide-client-only",
      enforce: "pre",
      transform(code, id) {
        if (id.includes("lucide-react/"))
          return code.replace(/["']use client["'];?/g, "");
      },
    },
  ],
  server: { strictPort: true },
});
