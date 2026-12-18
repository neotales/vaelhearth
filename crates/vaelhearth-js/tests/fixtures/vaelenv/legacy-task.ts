// Synthetic legacy task fixture: `vael:tasks` registration, no portable shim.
import { task } from "vael:tasks";

task("legacy_task", {
  description: "Synthetic legacy task declaration",
  run() {
    return { legacy_task: "ran" };
  },
});

export default {
  env: { IGNORED_DEFAULT: "must-not-ingest" },
};
