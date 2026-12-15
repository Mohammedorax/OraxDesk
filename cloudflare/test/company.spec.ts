import {applyD1Migrations,env} from "cloudflare:test";
import {beforeEach,expect,it} from "vitest";
import {companyApi,expire} from "../src/company/service";
import worker from "../src/company/index";

const db=env.COMPANY;
const now=()=>Math.floor(Date.now()/1000);
const id="01234567-1234-1234-1234-123456789abc";
const call=(who:string, body?:unknown,path=body?"session":"overview",iat=now())=>
  companyApi(new Request("https://company.test/api/"+path,body?{
    method:"POST", headers:{"Content-Type":"application/json"},body:JSON.stringify(body)
  }:{}),db,who,iat);

beforeEach(async()=>{
  await applyD1Migrations(db,env.COMPANY_MIGRATIONS);
  await db.batch(["sessions","actions","staff"].map(table=>db.prepare("DELETE FROM "+table)));
  await db.exec("INSERT INTO staff(subject,alias,role) VALUES ('manager','admin','admin'),('sup','super','supervisor'),('tech','first','technician'),('other','second','technician')");
});
it("requires configuration and a verified token before entering the portal API",async()=>{
  const req=new Request("https://company.test/api/overview");
  const bindings={COMPANY:db,AUTH_DOMAIN:"",AUDIENCE:"portal",CLIENT_ID:"portal",ASSETS:{} as Fetcher};
  expect((await worker.fetch(req,bindings)).status).toBe(503);
  expect((await worker.fetch(req,{...bindings,AUTH_DOMAIN:"example.test"})).status).toBe(401);
});
it("preserves Arabic display names and rejects ambiguous or unsafe staff labels", async()=>{
  const change={id:"tech",alias:"  أحمد   علي ",role:"technician",enabled:true};
  expect((await call("manager",change,"staff")).status).toBe(200);
  expect(await (await call("sup")).json()).toMatchObject({
    roster:expect.arrayContaining([expect.objectContaining({alias:"أحمد علي"})])
  });
  expect((await call("manager",{...change,id:"other",alias:"أحمد علي"},"staff")).status).toBe(409);
  for(const alias of ["فني\u202e123","=abc","فني\nجديد","فني\tجديد","س".repeat(49)]){
    expect((await call("manager",{...change,alias},"staff")).status).toBe(400);
  }
});
it("isolates staff, rejects late events and never accepts arbitrary customer data",async()=>{
  const start={id,seq:0,state:"starting"};
  expect((await call("unknown",start)).status).toBe(403);
  expect((await call("tech",{...start,clipboard:"private"})).status).toBe(400);
  expect((await call("tech",{...start,firstMs:20})).status).toBe(400);
  expect((await call("tech",start)).status).toBe(200);
  expect((await call("tech",start)).status).toBe(409);
  const active={id,seq:1,state:"active",firstMs:890,route:"direct"};
  expect((await call("tech",{...active,firstMs:0})).status).toBe(400);
  expect((await call("other",active)).status).toBe(409);
  expect((await call("tech",active)).status).toBe(200);
  expect(await (await call("other")).json()).toMatchObject({sessions:[],roster:[],log:[]});
  expect(await (await call("sup")).json()).toMatchObject({sessions:[{first_ms:890,alias:"first"}]});
  expect((await call("tech",{id,seq:2,state:"ended"})).status).toBe(200);
  expect((await call("tech",{...active,seq:3})).status).toBe(409);
  for (const period of ["day","month"]) {
    const path="reports?period="+period;
    expect(await (await call("sup",undefined,path)).json()).toMatchObject([
      {attempts:1,eligible:1,cancelled:0,ended:1,measured:1,under_two:1}
    ]);
    expect(await (await call("other",undefined,path)).json()).toEqual([]);
  }
});
it("revokes staff, protects admins, rejects previous tokens and purges at 90 days",async()=>{
  const change={id:"tech",alias:"first",role:"technician",enabled:false};
  await call("tech",{id,state:"starting",seq:0});
  expect((await call("sup",change,"staff")).status).toBe(403);
  expect((await call("manager",{...change,id:"manager"},"staff")).status).toBe(400);
  expect((await call("manager",change,"staff")).status).toBe(200);
  expect((await call("tech")).status).toBe(403);
  expect(await (await call("manager")).json()).toMatchObject({sessions:[{state:"expired"}],log:[{operation:"disable"}]});
  await call("manager",{...change,enabled:true},"staff");
  expect((await call("tech",undefined,"overview",now()-30)).status).toBe(403);
  expect((await call("tech",undefined,"overview",now()+3)).status).toBe(200);
  await expire(db,now()+90*86400);
  expect(await (await call("manager")).json()).toMatchObject({sessions:[],log:[]});
});
it("reports 100 simultaneous logical sessions and 200 at peak without touching the device registry",async()=>{
  for(const count of [100,200]){
    for(let i=count-100;i<count;i++){
      const sid=id.slice(0,-4)+i.toString(16).padStart(4,"0");
      expect((await call("tech",{id:sid,seq:0,state:"starting"})).status).toBe(200);
      expect((await call("tech",{id:sid,seq:1,state:"active"})).status).toBe(200);
    }
    const view=await (await call("sup")).json<{sessions:unknown[]}>();
    expect(view.sessions).toHaveLength(count);
  }
  await expire(db,now()+61);
  expect(await db.prepare("SELECT COUNT(*) FROM sessions WHERE state='expired'").first("COUNT(*)")).toBe(200);
  expect(await env.DB.prepare("SELECT name FROM sqlite_master WHERE name='sessions'").first()).toBeNull();
},30000);
