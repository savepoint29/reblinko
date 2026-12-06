# OAuth and OpenID Connect login

The original sign-in page supports GitHub OAuth, Google OpenID Connect and generic
OIDC. Settings → Connected accounts / SSO contains personal identity controls and,
for superadministrators, provider configuration. Local password sign-in remains
available. New external identities require ordinary registration to be enabled;
OAuth cannot initialize the first administrator. Set up a local administrator first.

**GitHub-only accounts require administrator local-password recovery before they
can add a password, connect another identity, or disconnect an identity.** GitHub
OAuth provides no signed authentication time or standard `max_age` guarantee, so
it cannot provide recent identity confirmation. Normal GitHub login still works;
GitHub binding works after current-password or linked-OIDC confirmation. An
OIDC-only account can confirm through its already linked OIDC provider and retain
self-service credential changes.

## Operator configuration

Set `BLINKO_PUBLIC_URL=https://notes.example.com` to the single trusted application
origin, with no path/query/fragment. The supported `compose.yaml` passes this
variable through from `.env`; restart/recreate the app after changing it. Native
processes read the same variable. Callback URLs never use Host, Forwarded or
X-Forwarded headers. The browser must access this same origin. Use TLS at a trusted
reverse proxy and forward `/api/v2/oauth/*` unchanged. Configure proxy access logs
to omit query strings on OAuth callbacks, and do not log request bodies. Application
request spans contain only the method and path. HTTPS sets Secure, HttpOnly,
SameSite=Lax browser-binding cookies; plain HTTP is permitted only for literal
loopback development origins.

Register this exact callback with the external provider:

```
https://notes.example.com/api/v2/oauth/PROVIDER_ID/callback
```

Use a GitHub **OAuth application**, not a GitHub Actions OIDC identity. Choose
GitHub in settings and enter its client ID and secret; endpoints are fixed to
GitHub. Google uses `https://accounts.google.com` discovery. Generic OIDC accepts
an issuer such as `https://login.example.com/realms/notes` or
`https://login.example.com/application/o/notes/`. Preserve the issuer exactly,
including a trailing slash, in both provider settings and the private allowlist.
Discovery appends `/.well-known/openid-configuration` after removing only the
issuer's terminating slash for URL construction. Discovery must return
the exact configured issuer, authorization/token/JWKS endpoints, and optionally
userinfo. This release accepts RSA RS256 ID tokens with a unique `kid` and validates
signature, issuer, audience/azp, nonce, subject, iat/exp/nbf and userinfo subject.
Explicit OIDC reauthentication requests prompt=login/max_age=0 and requires a
signed auth_time within five minutes (30-second clock allowance).
Providers must support authorization code + PKCE S256 and client-secret POST token
authentication. OIDC scopes are `openid profile`; GitHub requests `read:user`.

Enter secrets only in the password input in provider settings. Reads return
`has_secret`, never the secret; an empty update retains the existing secret.
Provider secrets and in-progress snapshots live in private PostgreSQL records;
protect database backups as credentials. Provider access/ID tokens are used only
during verification and are not persisted. Test checks reachable discovery/JWKS
and returns the callback URL; it does not prove client credentials or a live login.
GitHub Test checks its fixed configuration without logging into a live account.

A provider's protocol, issuer and client ID are immutable after saving. Changing
that identity domain requires a new provider ID and an explicit user binding.
Name, secret and enabled state can change. In-progress flows pin the old secret
and endpoints, but disabling the provider rejects both callback and exchange.

## Private issuers and outbound requests

Public endpoints must use HTTPS and resolve only to permitted public unicast
addresses. An operator may set `BLINKO_OAUTH_PRIVATE_ISSUERS` to comma-separated
exact issuer URLs, e.g. `https://identity.internal/realms/notes`. The issuer's
endpoints must share its origin. This permits explicitly approved loopback/private
addresses but never metadata/link-local, multicast, documentation, transition or
unspecified addresses. HTTP is permitted only for explicitly listed literal
loopback issuers in development. No admin web setting can change this allowlist.

Every outbound request resolves and validates all returned addresses, pins those
addresses to that connection, disables redirects and ambient HTTP proxies, uses
verified TLS, and limits response bytes to 256 KiB. DNS and connect timeouts are
five seconds; requests are bounded to ten seconds. DNS is rechecked for each
request. Environments requiring an outbound proxy must provide direct approved
network access for the provider; arbitrary proxy-side DNS cannot preserve the
address-pinning guarantee. No remote image URLs or email matching are used.

## Account controls and compatibility

Sign-in and callback are browser flows. A random HttpOnly cookie binds state,
exchange and recent proof to the initiating browser. Server-side state/PKCE/nonce
expires after five minutes. Callback consumes state atomically and redirects with
a one-use code (60 seconds), never a session JWT. The original callback page removes
the code from history, exchanges it over native JSON, then saves the existing
`user:token` session event. Both callback and exchange are no-store/no-referrer.

Identity confirmation is either the current local password or explicit fresh OIDC
authorization of an already linked identity, validated with signed `auth_time`.
Only the explicit OIDC confirmation exchange supplies a recent proof; ordinary
login and linking return `proof: null` and clear stale browser proof state. Missing
or old exchange/proof assurance fails closed. Password confirmation directly
supplies a proof. Proofs are stored only in browser session storage, valid five
minutes and once. Linking
consumes that proof at start and pins target account/authVersion. Unlinking checks
that a supported local password or another enabled provider remains. Disabled
identities do not count as usable methods. Unlink and OAuth-only password bootstrap
revoke earlier sessions/API tokens by incrementing authVersion. Existing local
password changes continue through the established old-password flow. A legacy
administrator password reset creates a usable local credential even if loginType
still says OAuth. Existing legacy 2FA remains a hard rejection, including OAuth.

Email and display names never merge accounts. New OAuth-only accounts have a
random local username, ordinary `user` role and an unparseable password marker.
Legacy `loginType`/`linkAccountId` rows are not rewritten or inferred as verified
identities. Historical OAuth users must recover through an existing valid local
method or an administrator's evidence-based recovery, then explicitly bind their
provider. Migration 0026 only adds new tables; migrations 0025 and earlier remain
unchanged. Rolling back the application disables new OAuth access; retain the
migration tables and ensure a working local administrator before rollback.

## Native routes

OpenAPI and both generated TypeScript clients are authoritative for DTO fields.
All JSON routes use `/api/v2/oauth`:

| Method and suffix | Access and behavior |
| --- | --- |
| GET `/providers` | Public enabled `{id,name,kind}` list |
| POST `/{id}/start` | `{mode:login/link/confirm,return_path,proof?}`; returns authorization URL and browser cookie; link/confirm require an authenticated owner |
| GET `/{id}/callback` | Provider state/code or denial; 303 to fixed completion page |
| POST `/exchange` | `{code}` + browser cookie → existing user/token, nullable recent proof, safe return path |
| GET `/admin/providers` | Superadmin redacted configuration |
| PUT `/admin/providers/{id}` | Superadmin `{id,name,kind,client_id,client_secret?,issuer?,enabled}` |
| POST `/admin/providers/{id}/test` | Superadmin metadata test and callback URL |
| GET `/identities` | Own `{has_password,identities:[{provider_id,name,enabled,can_confirm}]}`; GitHub has `can_confirm:false` |
| POST `/confirm` | Own `{password}` → one-use recent proof |
| POST `/identities/{id}/unlink` | Own `{proof}`; final-method guard and session revocation |
| POST `/password` | Own `{proof,password}`; only adds a missing local password; returns renewed user/token |

Return paths are limited to `/`, `/settings`, `/all`, `/resources`, `/review`.
No legacy `/api/auth/{provider}` or tRPC SSO transport is activated. Provider denial,
expired/replayed proof and conflicts return the fixed authorization failure page;
users can return to sign-in and retry. Successful explicit binding never changes
account ownership based on an email claim.

## Validation and remaining acceptance

Run focused simulated acceptance with:

```
python3 scripts/test-postgres.py --suite oauth_postgres
cargo test --locked --release -p blinko-native --test oauth_security
python3 scripts/test-oauth-browser.py
```

The PostgreSQL runner supplies the OAuth test child with its fixed loopback
trusted origin/issuer; ordinary CI needs no extra OAuth environment exports.
The browser runner owns a fresh isolated database, local files and loopback mock
issuer. Build the native release binary and web assets before running it. Real
GitHub/Google/self-hosted provider acceptance remains pending operator callback
registration and testing in their own environment. No live provider secrets,
production database, R2 bucket, deployment or Actions run are needed for fixtures.
