#!/usr/bin/env node
// A development tool, not shipped: the same stand-in as replay-broker.ts, as a run that is not set up
// for Google. Its hello lists no capability, so the page dims the Google controls and words a
// disconnect for a run that cannot reach Google. It is a file of its own because serve.ts starts a
// broker with a fixed environment.
//
//   node harness/serve.ts --broker harness/replay-broker-without-google.ts --port 4319
process.env.FABRIC_REPLAY_GOOGLE = "0";
await import("./replay-broker.ts"); // after the variable is set
