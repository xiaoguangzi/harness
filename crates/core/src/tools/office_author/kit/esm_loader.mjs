import { register } from "node:module";
import { pathToFileURL } from "node:url";

const hookPath = process.env.HARNESS_OFFICE_ESM_HOOK;
if (hookPath) {
  register(pathToFileURL(hookPath).href);
}
