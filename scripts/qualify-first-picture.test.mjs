import {test} from "node:test";
import assert from "node:assert/strict";
import {summarize,platforms} from "./qualify-first-picture.mjs";

function fixture() {
  return platforms.flatMap(os=>Array.from({length:30},(_,i)=>({
    run:os+"-"+i,os,version:"1.5.0",build:"sample",outcome:"drawn",firstDrawMs:900+i,
    packaged:true,physical:true,firstAttempt:true,freshProcess:true,referenceNetwork:true,
    routeHint:false,manualApproval:false
  })));
}
test("requires each OS and keeps the two-second limit strict",()=>{
  const rows=fixture();
  assert.equal(summarize(rows).pass,true);
  assert.equal(summarize(rows).results[0].medianMs,914.5);
  assert.equal(summarize(rows).results[0].p95Ms,928);
  assert.equal(summarize(rows.slice(1)).pass,false);
  rows[1].firstDrawMs=2000;
  assert.equal(summarize(rows).pass,false);
  rows[1].outcome="timeout";
  assert.equal(summarize(rows).results[0].failed,1);
  assert.equal(summarize(rows).pass,false);
});
test("excludes unqualified runs, rejects duplicates and mixed revisions",()=>{
  for(const key of ["physical","firstAttempt","packaged","freshProcess","referenceNetwork","routeHint","manualApproval"]){
    const rows=fixture();
    rows[0][key]=!rows[0][key];
    assert.equal(summarize(rows).pass,false);
    assert.equal(summarize(rows).excluded,1);
  }
  const rows=fixture();
  assert.throws(()=>summarize([...rows,rows[0]]));
  rows[0].build="other";
  assert.throws(()=>summarize(rows));
});
