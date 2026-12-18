// Synthetic legacy handler fixture (pre-adapter re-evaluation semantics):
// a task is registered via `vael:tasks`, then an object default carries a
// replacement handler for the same task. Handler invocation must run the
// default's handler, exactly as before the portable adapter. No `vael:env`.
import { task } from "vael:tasks";

task("check", {
  run() {
    return { winner: "registered" };
  },
});

export default {
  tasks: {
    check: {
      run() {
        return { winner: "default" };
      },
    },
  },
};
