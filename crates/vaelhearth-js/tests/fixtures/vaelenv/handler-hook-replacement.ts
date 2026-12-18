// Synthetic legacy hook fixture: task `if`/`timeout` hooks are registered
// via `vael:tasks`, then an object default carries replacements. Hook
// evaluation must run the default's hooks (pre-adapter re-evaluation).
import { task } from "vael:tasks";

task("guarded", {
  if() {
    return true;
  },
  timeout() {
    return 15;
  },
  run() {
    return { winner: "registered" };
  },
});

export default {
  tasks: {
    guarded: {
      if() {
        return false;
      },
      timeout() {
        return 42;
      },
      run() {
        return { winner: "default" };
      },
    },
  },
};
