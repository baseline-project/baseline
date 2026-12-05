// A tiny OpenID Connect provider for the browser test: discovery, JWKS, an
// authorize endpoint that signs the person in at once (as `login_hint`), and
// a token endpoint that checks PKCE and returns an RS256 ID token.
// SPDX-License-Identifier: GPL-2.0-or-later
import http from 'node:http';
import crypto from 'node:crypto';

const b64u = (buf) => Buffer.from(buf).toString('base64url');

/** Start on a free port. `groupsFor(email)` gives the groups claim. */
export async function startMockIdp({ groupsFor = () => ['Staff'] } = {}) {
  const { privateKey, publicKey } = crypto.generateKeyPairSync('rsa', { modulusLength: 2048 });
  const jwk = { ...publicKey.export({ format: 'jwk' }), kid: 'mock-1', use: 'sig', alg: 'RS256' };
  const codes = new Map();
  let issuer = '';
  const sign = (claims) => {
    const head = b64u(JSON.stringify({ alg: 'RS256', typ: 'JWT', kid: 'mock-1' }));
    const body = b64u(JSON.stringify(claims));
    const sig = crypto.sign('sha256', Buffer.from(`${head}.${body}`), privateKey);
    return `${head}.${body}.${b64u(sig)}`;
  };
  const json = (res, status, v) => {
    res.writeHead(status, { 'content-type': 'application/json' });
    res.end(JSON.stringify(v));
  };
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, issuer);
    if (url.pathname === '/.well-known/openid-configuration') {
      return json(res, 200, {
        issuer,
        authorization_endpoint: `${issuer}/authorize`,
        token_endpoint: `${issuer}/token`,
        jwks_uri: `${issuer}/jwks`,
        response_types_supported: ['code'],
        subject_types_supported: ['public'],
        id_token_signing_alg_values_supported: ['RS256'],
        code_challenge_methods_supported: ['S256'],
      });
    }
    if (url.pathname === '/jwks') return json(res, 200, { keys: [jwk] });
    if (url.pathname === '/authorize') {
      const q = url.searchParams;
      const code = b64u(crypto.randomBytes(16));
      const email = q.get('login_hint') || 'someone@example.test';
      codes.set(code, { nonce: q.get('nonce'), challenge: q.get('code_challenge'), client: q.get('client_id'), email });
      const back = new URL(q.get('redirect_uri'));
      back.searchParams.set('code', code);
      back.searchParams.set('state', q.get('state'));
      res.writeHead(302, { location: back.toString() });
      return res.end();
    }
    if (url.pathname === '/token' && req.method === 'POST') {
      let body = '';
      for await (const chunk of req) body += chunk;
      const form = new URLSearchParams(body);
      const plan = codes.get(form.get('code'));
      codes.delete(form.get('code'));
      if (!plan) return json(res, 400, { error: 'invalid_grant' });
      const verifier = form.get('code_verifier') || '';
      if (b64u(crypto.createHash('sha256').update(verifier).digest()) !== plan.challenge) {
        return json(res, 400, { error: 'invalid_grant', error_description: 'PKCE' });
      }
      const now = Math.floor(Date.now() / 1000);
      const name = plan.email.split('@')[0].split('.').map((w) => w[0].toUpperCase() + w.slice(1)).join(' ');
      const idToken = sign({
        iss: issuer, aud: plan.client, sub: `sub-${plan.email}`, email: plan.email, email_verified: true,
        name, groups: groupsFor(plan.email), nonce: plan.nonce, iat: now, exp: now + 600,
      });
      return json(res, 200, { access_token: 'mock', token_type: 'Bearer', expires_in: 600, id_token: idToken });
    }
    res.writeHead(404);
    res.end();
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  issuer = `http://127.0.0.1:${server.address().port}`;
  return { issuer, close: () => server.close() };
}
