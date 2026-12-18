// Synthetic legacy step fixture: a job step is registered via `vael:tasks`,
// then an object default carries a replacement step handler. Step invocation
// must run the default's handler (pre-adapter re-evaluation semantics).
import { job } from "vael:tasks";

job("deploy", {
  steps: [
    {
      id: "compile",
      run() {
        return { winner: "registered" };
      },
    },
  ],
});

export default {
  jobs: {
    deploy: {
      steps: [
        {
          id: "compile",
          run() {
            return { winner: "default" };
          },
        },
      ],
    },
  },
};
