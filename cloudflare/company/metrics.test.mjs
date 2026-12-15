import test from "node:test";
import assert from "node:assert/strict";
import {performanceSummary} from "./metrics.mjs";

test("timeouts stay in the denominator, in-flight and cancelled dials are separate", () => {
  const values = performanceSummary([
    {state:"active",first_ms:900}, {state:"failed",first_ms:null},
    {state:"starting",first_ms:null}, {state:"cancelled",first_ms:null}
  ]);
  assert.deepEqual(values, {pending:1,cancelled:1,eligible:2,drawn:1,fast:1,
    availability:"50%",fastRate:"50%",median:900,p95:900});
});

test("strict threshold and percentages do not round failures to 100%", () => {
  assert.equal(performanceSummary([]).availability,"—");
  const values = performanceSummary([{first_ms:2000}, {first_ms:500}, {state:"expired",first_ms:null}]);
  assert.equal(values.median,1250);
  assert.equal(values.p95,2000);
  assert.equal(values.fastRate,"33.3%");
  assert.equal(values.availability,"66.6%");
  const batch = Array(499).fill({first_ms:900});
  assert.equal(performanceSummary([...batch,{state:"failed",first_ms:null}]).fastRate,"99.8%");
});
