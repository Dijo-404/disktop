import { join } from "node:path";
import { disktop, envelope } from "./binary.mjs";

export function planAndApply(home, path, { planWith = [], applyWith = [] } = {}) {
  const plan = envelope(disktop(home, ["clean", "plan", "--path", path, ...planWith, "--json"]), "plan");
  const applied = disktop(home, ["clean", "apply", plan.data.plan.id, "--yes", ...applyWith, "--json"]);
  return { plan: plan.data.plan, apply: envelope(applied, "apply"), status: applied.status };
}

export const trashFiles = (home) => join(home, "data", "Trash", "files");

export const trashInfo = (home) => join(home, "data", "Trash", "info");
