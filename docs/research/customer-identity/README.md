# Zero Trust customer identity blueprint

Many customer identity (CIAM) systems check a customer once at sign-in and
trust every request that follows. Zero Trust means never trusting a request
without verifying it again. Defense in depth means layering controls so a
single failure does not compromise the system. Together they treat identity as
a control plane that keeps evaluating the customer after sign-in.

This page is research. It describes a reference architecture for customer
identity, not a Trogon product surface, and it records where common versions
of this blueprint overstate what a standard delivers.

## Request path

A request crosses every layer on its way to a service.

<CustomerIdentityLayers mode="request" />

## Revocation

Continuous evaluation runs beside the request path. A signal reaches the
enforcement points directly instead of waiting for a token to expire.

<CustomerIdentityLayers mode="revoke" />

## What still holds when a layer fails

Each layer assumes the one before it can be bypassed. The table names the
control that limits the damage when that happens.

| Layer | Stops | If it is bypassed |
| --- | --- | --- |
| Edge and pre-auth | Credential stuffing, bot signups, enumeration, SMS pumping | Passkeys leave nothing reusable to stuff. Risk scoring still sees the traffic. |
| Phishing-resistant authentication | Phishing, adversary-in-the-middle relays, weak recovery | Tokens stay short-lived and sender-constrained, so a stolen session has a small window. |
| Session and token hardening | Token theft from browser storage, replay, refresh token reuse | The gateway and SpiceDB still check each request, and revocation ends the session. |
| Fine-grained authorization | Broken object-level authorization, privilege creep in token claims | Services verify their own audience and refuse tokens minted for another service. |
| Continuous evaluation | Sessions outliving a password reset, device change or fraud finding | Short token lifetimes bound the exposure of an enforcement point that missed an event. |

## Corrections to common versions

**Revocation does not reach a self-contained JWT.** A signed access token that
services validate locally stays valid until it expires. Revocation within
seconds needs an enforcement point that acts on the event. The backend for
frontend can end the session, the gateway can deny the subject, or services can
introspect high-risk tokens ([RFC 7662](https://www.rfc-editor.org/rfc/rfc7662)).
Short lifetimes bound the gap. They do not close it.

**SSF delivers events to applications, not to every microservice.** The
[Shared Signals Framework](https://openid.net/wg/sharedsignals/) carries CAEP
and RISC events from a transmitter to the receivers that subscribed. Inside the
receiving system, an internal event bus has to fan the event out to the backend
for frontend, the gateway and any service that caches identity.

**OAuth 2.1 is still a draft.** The normative baseline today is the
[OAuth 2.0 Security Best Current Practice](https://www.rfc-editor.org/rfc/rfc9700)
(RFC 9700), which already requires PKCE and refresh token protection.
[OAuth 2.1](https://datatracker.ietf.org/doc/draft-ietf-oauth-v2-1/) is where it
is heading.

**Passkeys stop credential phishing, not session theft.** A
[WebAuthn](https://www.w3.org/TR/webauthn-3/) credential is bound to its origin,
so a relay site cannot use it. Malware that copies the session cookie after
sign-in is a separate threat. The backend for frontend cookie is still a bearer
credential unless it is bound to the device with
[Device Bound Session Credentials](https://w3c.github.io/webappsec-dbsc/).

**Customer devices have no managed posture.** Device posture comes from
workforce identity, where the organization manages the device. For customers
the signals are device reputation, fingerprinting and app attestation such as
App Attest and Play Integrity.

**Account recovery decides the real strength of sign-in.** A passkey-first
system that falls back to SMS, email links or a support agent is only as strong
as that fallback. Recovery, new credential enrollment and alerts for changes
belong to the authentication layer.

## Gaps outside the request path

- **Service-to-service identity.** The gateway exchanges the customer token for
  one scoped to the target service
  ([RFC 8693](https://www.rfc-editor.org/rfc/rfc8693) or
  [Transaction Tokens](https://datatracker.ietf.org/doc/draft-ietf-oauth-transaction-tokens/)),
  and each service authenticates with its own
  [workload identity](../../architecture/workload-identity.md). Passing the
  customer token through unchanged turns every service into a confused deputy.
- **Agents acting for customers.** Delegated access needs consent that is
  scoped, visible and revocable, using
  [Rich Authorization Requests](https://www.rfc-editor.org/rfc/rfc9396) and
  [CIBA](https://openid.net/specs/openid-client-initiated-backchannel-authentication-core-1_0.html)
  for approvals away from the agent's session.
- **Detection and response.** Sign-in, step-up and revocation outcomes feed the
  risk engine. Incident response needs mass session revocation and signing key
  rotation that services pick up without a deploy.
- **Administrative and support tooling.** Consoles that can impersonate a
  customer or reset a credential need their own strong authentication, approval
  and audit trail.
- **Privacy and conversion.** CIAM trades security against signup friction.
  Keep personal data out of tokens, collect only what a decision needs and
  show customers their active sessions so they can end them.
- **Availability and consistency.** Decide per decision whether SpiceDB and the
  identity provider fail open or closed. Most permission checks can accept
  bounded staleness. A check that must see a recent change, such as access
  removed a moment ago, passes the
  [ZedToken](https://authzed.com/docs/spicedb/concepts/consistency) returned by
  that write, which avoids the new enemy problem described in
  [Zanzibar](https://research.google/pubs/zanzibar-googles-consistent-global-authorization-system/).
- **Native apps.** Sign-in runs in the system browser
  ([RFC 8252](https://www.rfc-editor.org/rfc/rfc8252)), and app attestation
  stands in for the browser's origin checks.

## References

- [OAuth 2.0 for Browser-Based Applications](https://datatracker.ietf.org/doc/draft-ietf-oauth-browser-based-apps/)
  for the backend for frontend pattern.
- [DPoP](https://www.rfc-editor.org/rfc/rfc9449) and
  [mutual TLS client authentication](https://www.rfc-editor.org/rfc/rfc8705)
  for sender-constrained tokens.
- [SpiceDB](https://authzed.com/docs/spicedb/getting-started/discovering-spicedb) for relationship-based authorization.
- [OWASP API Security Top 10](https://owasp.org/API-Security/editions/2023/en/0x11-t10/)
  for the authorization failures SpiceDB checks prevent.
