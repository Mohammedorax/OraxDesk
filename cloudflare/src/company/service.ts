type Staff = {subject:string; role:"admin"|"supervisor"|"technician"; alias:string};
const reply = (status:number,error:string) => Response.json({error},{status});
const uuid = /^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/i;
const roles = ["supervisor","technician"];
const day = 86400;

export async function expire(db:D1Database, now = Math.floor(Date.now()/1000)) {
  await db.batch([
    db.prepare("UPDATE sessions SET state='expired' WHERE state IN ('active','starting') AND touched <= ?").bind(now-60),
    db.prepare("DELETE FROM sessions WHERE started <= ?").bind(now-90*day),
    db.prepare("DELETE FROM actions WHERE at <= ?").bind(now-90*day),
  ]);
}

// Only the verified identity from the worker is authoritative. Do not accept a
// customer ID, device number, addresses, or arbitrary log messages from clients.
export async function companyApi(request:Request, db:D1Database, subject:string, issued:number) {
  const path = new URL(request.url).pathname;
  const staff = await db.prepare(
    "SELECT subject,alias,role FROM staff WHERE subject=? AND enabled=1 AND valid_after<=?"
  ).bind(subject,issued).first<Staff>();
  if (!staff) return reply(403,"disabled");
  const now = Math.floor(Date.now()/1000);
  const admin = staff.role === "admin";
  const self = staff.role === "technician";
  if (request.method === "GET" && path === "/api/reports") {
    const period = new URL(request.url).searchParams.get("period");
    if (period !== "day" && period !== "month") return reply(400,"invalid_period");
    // Fixed offset for the company's reporting day in Aden. Aggregate the
    // entire retention window, independently of the dashboard's row limit.
    const format = period === "month" ? "%Y-%m" : "%Y-%m-%d";
    const report = db.prepare(
      "SELECT strftime(?,started,'unixepoch','+3 hours') AS period,COUNT(*) AS attempts,"+
      "SUM(state='ended') AS ended,SUM(state='failed') AS failed,"+
      "SUM(first_ms IS NOT NULL OR state IN ('ended','failed','expired') OR (state IN ('starting','active') AND touched<=?)) AS eligible,"+
      "SUM(state='cancelled' AND first_ms IS NULL) AS cancelled,"+
      "COUNT(first_ms) AS measured,SUM(CASE WHEN first_ms<2000 THEN 1 ELSE 0 END) AS under_two,"+
      "SUM(recoveries) AS recoveries,SUM(touched-started) AS duration "+
      "FROM sessions WHERE started>? "+(self?"AND owner=? ":"")+"GROUP BY period ORDER BY period DESC"
    );
    return Response.json((await report.bind(format,now-60,now-90*day,...(self?[subject]:[])).all()).results);
  }
  if (request.method === "GET" && path === "/api/overview") {
    const roster = self ? [] : (await db.prepare(
      "SELECT "+(admin ? "subject," : "")+"alias,role,enabled FROM staff ORDER BY alias"
    ).all()).results;
    const log = admin ? (await db.prepare(
      "SELECT actor,target,operation,at FROM actions WHERE at>? ORDER BY id DESC LIMIT 100"
    ).bind(now-90*day).all()).results : [];
    const query = db.prepare(
      "SELECT s.id,f.alias,s.started,s.touched,s.route,s.first_ms,s.recoveries,"+
      "CASE WHEN state IN ('starting','active') AND touched<=? THEN 'expired' ELSE state END AS state "+
      "FROM sessions s JOIN staff f ON f.subject=s.owner WHERE started>? "+
      (self ? "AND owner=? " : "")+"ORDER BY started DESC, id DESC LIMIT 500"
    );
    const sessions = (await query.bind(now-60,now-90*day,...(self?[subject]:[])).all()).results;
    return Response.json({me:{role:staff.role,alias:staff.alias},roster,log,sessions});
  }
  if (request.method !== "POST") return reply(404,"not_found");
  if (!request.headers.get("Content-Type")?.startsWith("application/json") ||
      Number(request.headers.get("Content-Length") ?? "0")>2048) return reply(400,"invalid");
  const text = await request.text();
  if (text.length > 2048) return reply(413,"too_large");
  const b = await Promise.resolve().then(()=>JSON.parse(text) as Record<string,unknown>).catch(()=>null);
  if (!b || typeof b !== "object" || Array.isArray(b)) return reply(400,"invalid");
  if (path === "/api/staff") {
    if (!admin) return reply(403,"forbidden");
    const {id,role,enabled} = b;
    const alias = typeof b.alias === "string"
      ? b.alias.normalize("NFC").replace(/ +/g, " ").replace(/^ | $/g, "")
      : "";
    if (typeof id !== "string" || !/^[\w|.:-]{3,160}$/.test(id) || id === subject ||
        !/^[a-zA-Zء-غف-ي][\w. ء-غف-ي٠-٩-]{2,47}$/u.test(alias) ||
        typeof role !== "string" || !roles.includes(role) || typeof enabled !== "boolean")
      return reply(400,"invalid_staff");
    if (await db.prepare("SELECT 1 FROM staff WHERE (subject=? AND role='admin') OR (alias=? AND subject<>?)")
      .bind(id,alias,id).first()) return reply(409,"reserved");
    await db.batch([
      db.prepare("INSERT INTO staff(subject,alias,role,enabled,valid_after) VALUES(?,?,?,?,?) "+
        "ON CONFLICT(subject) DO UPDATE SET alias=excluded.alias,role=excluded.role,enabled=excluded.enabled,"+
        "valid_after=excluded.valid_after WHERE staff.role<>'admin'")
        .bind(id,alias,role,Number(enabled),now+1),
      db.prepare("UPDATE sessions SET state='expired', touched=? WHERE owner=? AND state IN ('starting','active')")
        .bind(now,id),
      db.prepare("INSERT INTO actions(actor,target,operation,at) VALUES(?,?,?,?)")
        .bind(subject,id,enabled?"assign:"+role:"disable",now),
    ]);
    return Response.json({ok:true});
  }
  if (path !== "/api/session") return reply(404,"not_found");
  const {id,state,seq,route,firstMs,recoveries} = b;
  if (Object.keys(b).some(k=>!["id","state","seq","route","firstMs","recoveries"].includes(k)) ||
      typeof id !== "string" || !uuid.test(id) || typeof seq !== "number" || !Number.isSafeInteger(seq) || seq<0 ||
      typeof state !== "string" || !["starting","active","failed","ended","cancelled"].includes(state) ||
      (route !== undefined && route!=="direct" && route!=="relay") ||
      (firstMs !== undefined && (typeof firstMs!=="number" || !Number.isInteger(firstMs) || firstMs<=0 || firstMs>600000)) ||
      (recoveries !== undefined && (typeof recoveries!=="number" || !Number.isSafeInteger(recoveries) || recoveries<0)))
    return reply(400,"invalid_session");
  if (state === "starting" && (seq !== 0 || firstMs !== undefined || recoveries !== undefined || route !== undefined))
    return reply(400,"invalid_start");
  const result = state === "starting" && seq===0
    ? await db.prepare("INSERT OR IGNORE INTO sessions(id,owner,started,touched,state) VALUES(?,?,?,?,'starting')")
        .bind(id,subject,now,now).run()
    : await db.prepare("UPDATE sessions SET touched=?,state=?,seq=?,route=COALESCE(?,route),"+
        "first_ms=COALESCE(first_ms,?),recoveries=MAX(recoveries,?) WHERE id=? AND owner=? AND seq<? "+
        "AND state IN ('starting','active') AND ?<>'starting' AND touched>?")
        .bind(now,state,seq,route??null,firstMs??null,recoveries??0,id,subject,seq,state,now-60).run();
  if (!result.meta.changes) return reply(409,"stale");
  return Response.json({ok:true});
}
