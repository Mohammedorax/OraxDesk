// Summarize real first-draw evidence. Reconnects and assisted approval cannot
// silently inflate the pass rate. Never record addresses or account details.
import {readFileSync} from "node:fs";
import {pathToFileURL} from "node:url";

export const platforms = ["windows","macos","linux"];
export function summarize(records) {
  const groups = new Map(platforms.map(os=>[os,[]]));
  const runs = new Set();
  let excluded = 0;
  let build;
  for (const row of records) {
    if (!row || !groups.has(row.os) || typeof row.run !== "string" || !row.run ||
        typeof row.build !== "string" || !row.build) throw Error("Missing run, build or OS");
    if (runs.has(row.run)) throw Error("Duplicate run ID");
    runs.add(row.run);
    if (row.version !== "1.5.0" || row.packaged !== true || row.referenceNetwork !== true ||
        row.freshProcess !== true || row.firstAttempt !== true || row.routeHint !== false ||
        row.manualApproval !== false || row.physical !== true) {
      excluded++;
      continue;
    }
    if (build && row.build !== build) throw Error("Mixed source revisions");
    build=row.build;
    const duration=row.firstDrawMs;
    if (row.outcome === "drawn" && (!Number.isFinite(duration) || duration<=0))
      throw Error("Missing or invalid draw time");
    groups.get(row.os).push(row.outcome === "drawn" ? duration : null);
  }
  const results=Array.from(groups,([os,rows])=>{
    const times=rows.filter(n=>n!==null).sort((a,b)=>a-b);
    const count=times.length;
    const under=times.filter(t=>t<2000).length;
    return {
      os,attempts:rows.length,failed:rows.length-count,underTwo:under,
      medianMs:count?(times[Math.floor(count/2)]+times[Math.floor((count-1)/2)])/2:null,
      p95Ms:times[Math.ceil(count*0.95)-1]??null,maxMs:times.at(-1)??null,
      pass:rows.length>=30 && under===rows.length,
    };
  });
  return {build:build??null,excluded,results,pass:results.every(r=>r.pass)};
}

if (process.argv[1] && import.meta.url===pathToFileURL(process.argv[1]).href) {
  const rows=readFileSync(process.argv[2]??0,"utf8").split(/\r?\n/).filter(Boolean).map(line=>JSON.parse(line));
  const report=summarize(rows);
  console.log(JSON.stringify(report,null,2));
  if (!report.pass) process.exitCode=1;
}
