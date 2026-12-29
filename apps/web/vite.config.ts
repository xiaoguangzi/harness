import { defineConfig } from "vite"
import tailwindcss from "@tailwindcss/vite"

export default defineConfig({
  plugins: [tailwindcss()],
  // An already-open desktop window may still ask for chunks from the previous
  // build (lazy routes such as Trajectory/Markdown). Emptying dist deletes
  // those hashed files and turns the next navigation into a blank screen.
  build: { emptyOutDir: false },
})
