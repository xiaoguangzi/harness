import { pathToFileURL } from "node:url";
import path from "node:path";

export async function resolve(specifier, context, nextResolve) {
  try {
    return await nextResolve(specifier, context);
  } catch (err) {
    if (
      specifier &&
      !specifier.startsWith(".") &&
      !specifier.startsWith("/") &&
      !specifier.startsWith("node:") &&
      !specifier.startsWith("file:")
    ) {
      const base = process.env.HARNESS_OFFICE_NODE_DIR;
      if (base) {
        const parentURL = pathToFileURL(path.join(base, "package.json")).href;
        return await nextResolve(specifier, { ...context, parentURL });
      }
    }
    throw err;
  }
}
