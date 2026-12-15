import {performanceSummary} from "./metrics.mjs";
import {Auth0Client} from "@auth0/auth0-spa-js";

const $ = id => document.getElementById(id);
const labels = {admin:"مدير", supervisor:"مشرف", technician:"فني", starting:"جارٍ الاتصال",
  active:"نشطة", expired:"توقف التحقق", failed:"فشلت", cancelled:"أُلغيت", ended:"انتهت",
  direct:"مباشر", relay:"مرحّل", disable:"تعطيل", "assign:technician":"اعتماد فني", "assign:supervisor":"اعتماد مشرف"};
let client;
const status = value => { $("status").textContent = value; };
const time = epoch => new Date(epoch*1000).toLocaleString("ar-EG-u-nu-latn",{timeZone:"Asia/Aden"});
const cell = (tag,text) => {
  const el=document.createElement(tag);
  if(text instanceof Node) el.append(text);
  else el.textContent=text ?? "—";
  return el;
};
const columns=["الفني","البداية","الحالة","المسار","المدة بالثواني","أول صورة بالمللي ثانية","الاستعادات"];
function table(tab,titles,rows){
  const box=$(tab).querySelector(".table");
  box.replaceChildren();
  if(!rows.length){box.append(cell("p","لا توجد سجلات للعرض."));return;}
  const t=document.createElement("table");
  for (const [i,row] of [titles,...rows].entries()){
    const line=t.insertRow();
    for(const [column,field] of row.entries()) {
      const item=i?document.createElement("td"):cell("th",field);
      if(i) {
        const label=cell("span",titles[column]);
        label.className="compact-label";
        label.setAttribute("aria-hidden","true");
        const content=cell("bdi",field);
        item.replaceChildren(label,content);
      } else item.scope="col";
      line.append(item);
    }
  }
  box.append(t);
}
function csv(rows, titles=columns, name="sessions"){
  const quote = value => '"'+String(value??"").replaceAll('"','""').replace(/^[=+@-]/,"'$&")+'"';
  const blob = new Blob(["\uFEFF",[titles,...rows].map(row=>row.map(quote).join(",")).join("\r\n")],{type:"text/csv;charset=utf-8"});
  const a=document.createElement("a");
  a.href=URL.createObjectURL(blob);a.download="oraxdesk-"+name+".csv";a.click();
  setTimeout(()=>URL.revokeObjectURL(a.href),1000);
}
async function api(path,body){
  const res=await fetch("/api/"+path,{
    signal: AbortSignal.timeout(10000),
    method:body?"POST":"GET",
    headers:{"Authorization":"Bearer "+await client.getTokenSilently(),"Content-Type":"application/json"},
    body:body?JSON.stringify(body):undefined
  });
  if(res.status===401 || res.status===403) clearWorkspace();
  if(!res.ok) throw Error(String(res.status));
  return res.json();
}
function show(tab){
  for(const btn of document.querySelectorAll("[data-tab]")){
    const active=btn.dataset.tab===tab;
    $(btn.dataset.tab).hidden=!active;
    btn.setAttribute("aria-pressed",String(active));
  }
}
async function assign(body){
  if(!confirm("تأكيد تعديل صلاحيات "+body.alias+"؟ ستنتهي صلاحية اعتماده السابق."))return;
  try{await api("staff",body); $("edit").reset(); await load();}
  catch(error){
    status(error.message==="409" ? "الاسم مستخدم أو الحساب محمي. راجع بيانات الفني." :
      "تعذّر اعتماد التغيير. تحقّق من الصلاحيات ومعرّف الحساب واسم الفني.");
  }
}
function render({me,sessions,roster,log}){
  const admin=me.role==="admin";
  $("intro").hidden=true;
  $("workspace").hidden=false;
  $("edit").hidden=!admin;
  document.querySelector('[data-tab="staff"]').hidden=me.role==="technician";
  document.querySelector('[data-tab="audit"]').hidden=!admin;
  if((!admin && !$("audit").hidden) || me.role==="technician")show("sessions");
  const summary = performanceSummary(sessions);
  const stats = [
    ["جلسات نشطة", sessions.filter(s=>s.state==="active").length],
    ["نجاح عرض أول صورة", summary.availability],
    ["أقل من ثانيتين", summary.fastRate],
    ["وسيط أول صورة (مللي ثانية)", summary.median],
    ["المئين 95 (مللي ثانية)", summary.p95],
  ];
  $("coverage").textContent = "ظهرت صورة في " + summary.drawn + " من " + summary.eligible +
    " محاولة محسومة، منها " + summary.fast + " خلال أقل من ثانيتين. قيد الانتظار " + summary.pending +
    "، أُلغيت قبل العرض " + summary.cancelled + "، انتهت بفشل " + sessions.filter(s=>s.state==="failed").length + ".";
  $("stats").replaceChildren(...stats.map(([title,value])=>{const c=cell("div",title);c.append(cell("b",value));return c;}));
  const rows=sessions.map(s=>[s.alias,time(s.started),labels[s.state],labels[s.route]??"—",s.touched-s.started,s.first_ms,s.recoveries]);
  table("sessions",columns,rows);
  $("export").onclick=()=>csv(rows);
  table("staff",["الفني","الدور","الحالة","الإجراء"],roster.map(s=>{
    const toggle=cell("button",s.enabled?"تعطيل":"تفعيل");
    toggle.onclick=()=>assign({id:s.subject,alias:s.alias,role:s.role,enabled:!s.enabled});
    return [s.alias,labels[s.role],s.enabled?"مفعّل":"معطّل",admin&&s.role!=="admin"?toggle:"—"];
  }));
  table("audit",["الوقت","المشرف","الحساب","الإجراء"],log.map(a=>[time(a.at),a.actor,a.target,labels[a.operation]]));
  status(me.alias+" · "+labels[me.role]+" · "+new Date().toLocaleTimeString("ar"));
}
let revision=0;
function clearWorkspace(){
  revision++;
  $("workspace").hidden=true;
  $("intro").hidden=false;
  $("export").onclick=null;
  $("edit").reset();
  $("coverage").textContent="";
  $("status").textContent="";
  document.querySelectorAll(".table,#stats").forEach(el=>el.replaceChildren());
}
let loading=false, signingOut=false;
async function load(){
  if(loading || signingOut || document.hidden)return;
  loading=true;
  const startRevision=revision;
  try{
    const data=await api("overview");
    if(!document.hidden && startRevision===revision)render(data);
  }
  catch{
    clearWorkspace();
    status("تعذّر التحقق من الجلسة. تأكد من اعتماد الحساب والتحقق بخطوتين ثم أعد تسجيل الدخول.");
  }finally{
    loading=false;
    if(!document.hidden && startRevision!==revision && !$("status").textContent)void load();
  }
}
async function start(){
  const config=await fetch("/api/config");
  if(!config.ok)throw Error();
  const {domain,clientId,audience}=await config.json();
  client=new Auth0Client({domain,clientId,authorizationParams:{audience,redirect_uri:location.origin+"/"}});
  if(new URLSearchParams(location.search).has("code")){
    await client.handleRedirectCallback();
    history.replaceState(null,"","/");
  }else await client.checkSession();
  $("auth").disabled=false;
  if(!await client.isAuthenticated()){
    status("يُطلب التحقق بخطوتين لحماية الحساب.");
    $("auth").onclick=()=>client.loginWithRedirect();
    return;
  }
  $("auth").textContent="تسجيل الخروج";
  $("auth").onclick=()=>{
    signingOut=true;
    clearWorkspace();
    $("auth").disabled=true;
    return client.logout({logoutParams:{returnTo:location.origin+"/"}}).catch(()=>{
      status("تعذّر إنهاء تسجيل الخروج. أغلق هذه النافذة أو أعد المحاولة.");
      $("auth").disabled=false;
    });
  };
  document.querySelectorAll("[data-tab]").forEach(btn=>btn.onclick=()=>show(btn.dataset.tab));
  $("reload").onclick=load;
  for(const period of ["day","month"]) $(period).onclick=async()=>{
    try {
      const snap=revision;
      const data=await api("reports?period="+period);
      if (snap!==revision || document.hidden) return;
      csv(data.map(r=>[r.period,r.attempts,r.eligible,r.cancelled,r.ended,r.failed,r.measured,r.under_two,r.recoveries,r.duration]),
        ["الفترة","المحاولات","المحسومة","الملغاة قبل الصورة","المكتملة","الفاشلة","القياسات","أقل من ثانيتين","الاستعادات","الثواني"],period);
    }catch{status("تعذّر تنزيل التقرير. تحقق من صلاحية الحساب والاتصال.");}
  };
  $("edit").onsubmit=e=>{e.preventDefault();void assign({...Object.fromEntries(new FormData(e.target)),enabled:true});};
  document.addEventListener("visibilitychange",()=>{
    if(document.hidden)clearWorkspace();
    else void load();
  });
  await load();
  setInterval(()=>{if(!document.hidden)void load();},30000);
}
start().catch(()=>status("خدمة تسجيل الدخول غير متاحة حاليًا. حاول لاحقًا أو تواصل مع مسؤول النظام."));
