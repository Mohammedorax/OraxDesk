import { createRemoteJWKSet, jwtVerify } from "jose";
import { companyApi, expire } from "./service";

interface Bindings {
  COMPANY: D1Database;
  ASSETS: Fetcher;
  AUTH_DOMAIN: string;
  CLIENT_ID: string;
  AUDIENCE: string;
}

const json = (error: string, status: number) => Response.json({ error }, { status });
let provider: { issuer: string; keys: ReturnType<typeof createRemoteJWKSet> } | undefined;

async function handle(request: Request, env: Bindings) {
  const url = new URL(request.url);
  if (!url.pathname.startsWith("/api/")) return env.ASSETS.fetch(request);
  if (!env.AUTH_DOMAIN || !/^[a-z0-9.-]+$/i.test(env.AUTH_DOMAIN) ||
      !env.CLIENT_ID || !env.AUDIENCE || !env.COMPANY) return json("not_configured", 503);
  if (url.pathname === "/api/config" && request.method === "GET")
    return Response.json({domain:env.AUTH_DOMAIN, clientId:env.CLIENT_ID, audience:env.AUDIENCE});
  const token = request.headers.get("Authorization")?.match(/^Bearer ([\w.-]{40,8192})$/)?.[1];
  if (!token) return json("login_required", 401);
  const issuer = "https://" + env.AUTH_DOMAIN + "/";
  if (provider?.issuer !== issuer) {
    provider = {issuer,keys:createRemoteJWKSet(new URL(".well-known/jwks.json",issuer))};
  }
  const verified = await jwtVerify(token, provider.keys, {
    algorithms:["RS256"], issuer, audience:env.AUDIENCE,
    requiredClaims:["sub","iat","exp"], maxTokenAge:"1h",
  }).catch(() => null);
  const identity = verified?.payload;
  if (!identity?.sub || !identity.iat || identity.azp !== env.CLIENT_ID ||
      identity["https://oraxdesk.app/mfa"] !== true) return json("login_required",401);
  return companyApi(request, env.COMPANY, identity.sub, identity.iat);
}

export default {
  async fetch(request: Request, env: Bindings) {
    const response = await handle(request,env).catch(()=>json("temporarily_unavailable",503));
    const out = new Response(response.body,response);
    out.headers.set("Cache-Control","private, no-store");
    out.headers.set("X-Content-Type-Options","nosniff");
    out.headers.set("Referrer-Policy","no-referrer");
    const domain = /^[a-z0-9.-]+$/i.test(env.AUTH_DOMAIN) ? "https://" + env.AUTH_DOMAIN : "";
    out.headers.set("Content-Security-Policy", "default-src 'self'; frame-ancestors 'none'; object-src 'none'; base-uri 'none'; connect-src 'self' " + domain + "; frame-src " + (domain || "'none'"));
    return out;
  },
  scheduled(_event: ScheduledController, env: Bindings, ctx: ExecutionContext) {
    ctx.waitUntil(expire(env.COMPANY));
  },
};
