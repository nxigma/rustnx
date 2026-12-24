# Authentication Security Model

What `rustnx-auth` and `rustnx-web` defend against, how, and which regression test proves it. Run them with `cargo test -p rustnx-auth -p rustnx-web`. Test paths are `crates/<crate>/tests/<file>.rs::<test>`.

Treat this page as the contract: a change that weakens a row must change its test, and reviewers should ask why.

## Cookie Tickets

| Threat | Defense | Regression tests |
|---|---|---|
| Reading or editing the session cookie | Tickets are encrypted and authenticated (AES-GCM or ChaCha20-Poly1305) with Data Protection; a purpose per scheme isolates cookies of other schemes and apps | `auth/cookie.rs::sign_in_writes_a_protected_cookie_that_authenticates_later_requests`, `::tampered_or_foreign_cookies_are_rejected`, `web/data_protection.rs::tampering_is_detected`, `::purposes_and_applications_are_isolated` |
| Splicing, dropping, or inflating cookie chunks | Chunks are reassembled and then authenticated as one payload; at most 64 chunks; leftover chunks are deleted | `auth/cookie_events.rs::missing_tampered_or_bogus_chunks_read_as_anonymous`, `::smaller_cookies_and_sign_out_delete_leftover_chunks`, `auth/cookie.rs::oversized_tickets_fail_when_chunking_is_disabled` |
| Replaying an old cookie after it expires | The expiry is inside the authenticated ticket and checked on the server, not only by the browser's `Max-Age` | `auth/cookie.rs::expired_tickets_are_rejected`, `::sliding_expiration_renews_after_half_the_lifetime` |
| A leaked key keeps sessions alive | Key rotation keeps existing sessions; revoking a key signs out exactly the sessions it protected | `auth/cookie.rs::key_rotation_keeps_sessions_and_revocation_ends_them`, `web/data_protection.rs::keys_rotate_and_old_payloads_remain_readable`, `::revoked_keys_cannot_unprotect` |
| A revoked user keeps a valid cookie | `on_validate_principal` can reject (and delete) or replace the principal on every request | `auth/cookie_events.rs::validate_principal_can_reject_and_delete_the_cookie`, `::validate_principal_can_replace_the_principal_and_renew_the_cookie` |
| Sign-out racing a sliding renewal | Sign-out always wins and deletes the cookie | `auth/cookie.rs::sign_out_deletes_the_cookie_even_when_a_renewal_was_pending` |
| Script access or plaintext transport | `HttpOnly`, `SameSite=Lax`, and `Secure` by default | `auth/cookie.rs::sign_in_writes_a_protected_cookie_that_authenticates_later_requests` |

## CSRF

| Threat | Defense | Regression tests |
|---|---|---|
| Cross-site form posts | Double-submit tokens (HMAC or Data Protection) validated on unsafe methods | `web/antiforgery.rs::issues_reuses_and_validates_tokens_via_middleware`, `web/antiforgery_formats.rs::data_protection_tokens_validate_and_differ_per_issue` |
| A token issued to one user used for another (login CSRF, fixation) | Tokens are bound to the signed-in user and rotate on sign-in and sign-out | `auth/csrf.rs::sign_in_rotates_tokens_and_binds_them_to_the_user`, `::tokens_survive_sliding_renewal_but_not_a_different_user`, `::sign_out_rotates_back_to_an_anonymous_token`, `web/antiforgery.rs::session_binding_and_rotation_invalidate_stale_tokens` |
| Token smuggling with duplicate fields | Duplicate form tokens are rejected | `web/antiforgery.rs::accepts_urlencoded_form_field_token_and_rejects_duplicates` |
| Subdomain cookie injection | `__Host-` prefix and `Secure` over HTTPS | `web/antiforgery.rs::https_uses_host_prefix_and_secure_attribute` |
| Weak HMAC keys | Short signing keys fail at startup | `web/antiforgery.rs::rejects_short_signing_key` |

## JWT Bearer And Key Rotation

| Threat | Defense | Regression tests |
|---|---|---|
| Algorithm confusion (a public key used as an HMAC secret), `alg: none` | Key sets accept only asymmetric algorithms that match the key type; `oct` and encryption keys are ignored; `none` is never parsed | `auth/jwks.rs::rejects_algorithm_confusion_and_unusable_keys` |
| Tokens for another API or issuer | Key sets require an audience; a configured `iss` / `aud` must be present and match | `auth/jwks.rs::discovery_validates_tokens_and_caches_the_keys`, `::invalid_configurations_fail_the_build` |
| Expired or not-yet-valid tokens | `exp` and `nbf` on by default | `auth/auth.rs::jwt_validates_nbf_and_accepts_case_insensitive_bearer_scheme` |
| Rotation races: a new key used before the cache refreshes | An unknown `kid` refreshes once; concurrent requests share that refresh | `auth/jwks.rs::unknown_keys_refresh_once_and_are_rate_limited` |
| Refresh storms from random `kid`s | Unknown-key refreshes are rate-limited to one per `refresh_interval`; scheduled refreshes use `Cache-Control`, jitter, and `ETag` | `auth/jwks.rs::unknown_keys_refresh_once_and_are_rate_limited`, `::scheduled_refresh_honours_cache_control_and_etag` |
| A client disconnect delaying a rotated-in key | A refresh dropped mid-fetch gives its rate-limit slot back, so the next request refreshes | `auth/jwks.rs::an_abandoned_refresh_does_not_use_up_the_rate_limit` |
| Issuer outage | Last known good keys keep working; with no keys at all, requests fail closed (`401`) and the issuer is not hammered | `auth/jwks.rs::keeps_the_last_known_keys_when_the_issuer_is_down`, `::an_unreachable_issuer_fails_closed_without_hammering_it` |
| Metadata over plaintext | `https` required unless explicitly turned off for development | `auth/jwks.rs::invalid_configurations_fail_the_build` |

## OpenID Connect And OAuth Sign-In

| Threat | Defense | Regression tests |
|---|---|---|
| Login CSRF: an attacker's code and `state` completed in the victim's browser | A random correlation id in the protected `state` must match an HttpOnly cookie set in the browser that started sign-in | `auth/oidc.rs::rejects_forged_or_mismatched_callbacks`, `auth/oauth.rs::generic_oauth_with_claim_actions_and_events` |
| Callback replay | The correlation cookie is deleted on use, so a `state` works once | `auth/oidc.rs::rejects_forged_or_mismatched_callbacks`, `auth/oauth.rs::github_sign_in_with_hidden_email` |
| Forged or edited `state` | `state` is Data Protection-protected per scheme; a state from another provider is rejected | `auth/oidc.rs::rejects_forged_or_mismatched_callbacks`, `auth/oauth.rs::google_and_microsoft_side_by_side` |
| Stolen authorization codes | PKCE `S256` on by default; the fake providers verify the verifier on every sign-in | `auth/oidc.rs::rejects_forged_or_mismatched_callbacks`, all `auth/oauth.rs` sign-ins |
| ID token replay or substitution | `nonce`, signature, issuer, audience = client id, `azp`, and lifetime are checked | `auth/oidc.rs::rejects_forged_or_mismatched_callbacks` |
| HMAC-signed ID tokens forged by anyone who knows a public key | HS* ID tokens are accepted only for confidential clients and verified with the client secret | `auth/oidc.rs::hmac_id_tokens_use_the_client_secret` |
| Userinfo from another user mixed in | Userinfo `sub` must equal the ID token `sub` | `auth/oidc.rs::form_post_userinfo_and_events` |
| Unverified email used as identity (GitHub) | Only the primary verified address is taken from `/user/emails` | `auth/oauth.rs::github_sign_in_with_hidden_email` |
| Token endpoint errors treated as success | Errors are detected even when sent with `200` (GitHub) | `auth/oauth.rs::github_sign_in_with_hidden_email` |
| Client secret exposure | `client_secret_basic`, `client_secret_jwt` (the secret is never sent), and `private_key_jwt` (no shared secret); assertions carry a fresh `jti` | `auth/oidc.rs::client_secret_basic_and_post`, `::jwt_client_authentication` |
| Cross-site `form_post` callbacks losing the correlation cookie | `form_post` uses a `SameSite=None; Secure` correlation cookie | `auth/oidc.rs::form_post_userinfo_and_events` |

## Challenges And Return URLs

| Threat | Defense | Regression tests |
|---|---|---|
| Open redirect via `returnUrl` | Redirects after cookie sign-in and sign-out and after remote round trips only follow local URLs (`/path`, not `//host`, `/\host`, or absolute URLs), matching ASP.NET Core's `IsLocalUrl` | `auth/cookie_events.rs::sign_in_and_sign_out_only_redirect_to_local_return_urls`, `::is_local_url_matches_aspnet_core`, `auth/oidc.rs::federated_sign_out`, `auth/oauth.rs::generic_oauth_with_claim_actions_and_events` |
| Header or query injection through the return URL | The return URL is escaped into the login redirect | `auth/parity.rs::browser_redirects_carry_an_escaped_return_url` |
| APIs receiving login pages | Non-browser schemes and AJAX requests get `401` / `403` Problem Details with `WWW-Authenticate`, not redirects | `auth/lifecycle.rs::browser_scheme_challenges_redirect_and_other_schemes_return_problem_details`, `auth/cookie_events.rs::ajax_requests_get_status_codes_instead_of_redirects` |
| A declined consent shown as an error | `access_denied` goes to `access_denied_path` with the return URL | `auth/oidc.rs::access_denied_and_remote_failure_handling`, `auth/oauth.rs::generic_oauth_with_claim_actions_and_events` |

## Fail-Closed Configuration

| Threat | Defense | Regression tests |
|---|---|---|
| Protected endpoints served without authorization | Authorization metadata without `use_authorization()` fails the request instead of allowing it | `auth/auth.rs::protected_endpoint_fails_closed_when_use_authorization_is_omitted` |
| Forgotten `[Authorize]` | `set_fallback_policy` protects unmarked endpoints | `auth/auth.rs::fallback_policy_protects_unmarked_routes_while_allow_anonymous_remains_open` |
| Misconfiguration discovered in production | Missing keys, short secrets, missing Data Protection, invalid paths or endpoints, and unknown default schemes fail `build()` | `invalid_*` tests in `auth/cookie.rs`, `auth/cookie_events.rs`, `auth/jwks.rs`, `auth/oidc.rs`, `auth/oauth.rs`, `auth/auth.rs`; `auth/lifecycle.rs::service_registration_rejects_duplicate_and_unknown_default_schemes` |
| Timing attacks on API keys | `constant_time_eq` for comparisons | `auth/auth.rs::invalid_options_fail_the_build_and_constant_time_eq` |
| API keys accepted without any check | `add_api_key` needs exactly one of `with_validator`, `with_service_validator`, or `with_store` | `auth/api_key_store.rs::one_validation_source_is_required` |

## Database-Backed API Keys

`ApiKeyOptions::with_store` (see [auth.md](./auth.md#api-keys)).

| Threat | Defense | Regression tests |
|---|---|---|
| A leaked key table gives working keys | Only the SHA-256 of the whole key is stored. Keys carry 256 random bits, so a slow password hash adds nothing | `auth` unit test `api_key_store::tests::generated_keys_parse_hash_and_verify`, `auth/api_key_store.rs::stored_keys_authenticate_and_bad_keys_fail` |
| Timing attacks on the stored hash | The hash is compared in constant time | `api_key_store::tests::generated_keys_parse_hash_and_verify` |
| Wrong secret, expired key, or a key from another environment | The full key must hash to the stored hash; `expires_at` is checked; a key with another tag (`rnx_test_` for `rnx_live`) fails without a lookup | `auth/api_key_store.rs::stored_keys_authenticate_and_bad_keys_fail` |
| Guessed keys flooding the database | Malformed keys are rejected before the store is asked. Unknown ids are cached like known ones. A full cache drops expired entries, then unknown ids, before known keys | `auth/api_key_store.rs::lookups_are_cached_until_invalidated`, `api_key_store::tests::a_flood_of_unknown_ids_does_not_evict_known_keys` |
| A revoked key keeps working | `ApiKeyCache::invalidate(id)` drops it at once; otherwise it lasts at most `with_cache_ttl` (60 s) | `auth/api_key_store.rs::lookups_are_cached_until_invalidated` |
| A database outage lets requests through, or its error leaks | A store error fails authentication with a generic message, is logged, and is not cached | `auth/api_key_store.rs::store_errors_fail_closed_and_are_not_cached` |
| One request's lookup runs with another request's services | The store is resolved from each request's DI scope | `auth/api_key_store.rs::the_store_runs_in_the_request_scope_and_ttl_zero_disables_caching` |

## Rate Limits Per Plan

`RateLimitPolicy::per_claim` and `per_tier` (see [rate-limiting.md](./rate-limiting.md#limits-per-plan)).

| Threat | Defense | Regression tests |
|---|---|---|
| Anonymous callers or unknown plans going unlimited | A tiered policy needs a `fallback`, which they get; `add_policy` panics without one | `web/rate_limit.rs::tiered_policies_need_a_fallback`, `::tiered_policies_limit_each_tier_and_caller_separately_and_send_ratelimit_headers` |
| One customer using up another's quota | Each tier has its own limiter, with a bucket per user (`sub`) | `auth/rate_limit.rs::per_claim_rate_limits_follow_the_users_plan` |
| A forged plan | The tier comes only from an authenticated principal's claims, which the scheme verified | `auth/rate_limit.rs::per_claim_rate_limits_follow_the_users_plan` (anonymous requests use the fallback) |
| Header injection through a tier name | Tier names are quoted and escaped, and characters outside printable ASCII are dropped | `web` unit test `rate_limit::tier_tests::tier_names_are_quoted_and_cannot_inject_header_parameters` |

## Residual Risks

These are known limits, not bugs. Most match ASP.NET Core's defaults.

- **No server-side session store.** The whole ticket lives in the cookie (ASP.NET Core's default; it also offers `ITicketStore`). To revoke one user's sessions, check a security stamp in `on_validate_principal`; revoking a Data Protection key signs out everyone whose cookie it protected.
- **Remote sign-in lifetime is enforced by the browser.** The correlation cookie's `Max-Age` (15 minutes) bounds a sign-in round trip; the protected `state` carries no server-checked timestamp. This matches ASP.NET Core; the correlation check still makes a `state` single-use.
- **OAuth has no ID token.** With `add_oauth` and the presets, identity is whatever the provider's user endpoint returns for the access token. Prefer `add_openid_connect` where the provider supports it.
- **No OpenID Connect back-channel or front-channel logout**, and no automatic refresh-token rotation: saved tokens are refreshed by the application.
- **Key refreshes run in the request that needs them.** They are single-flight and an abandoned one gives its slot back, but the fetch is not detached into a background task as in recent ASP.NET Core versions.
- **No sender-constrained tokens** (DPoP, mutual TLS) for JWT Bearer.
- **The API key cache is per process.** `ApiKeyCache::invalidate` affects the instance it runs on. With several instances, a revoked key keeps working on the others until `with_cache_ttl` passes. Lower the TTL, or broadcast revocations and call `invalidate` on each instance.
- **Unknown API key ids still reach the store once each.** Caching unknown ids stops repeats, not a stream of new random ids. Rate limit unauthenticated traffic by IP in front of the application, or on the endpoints.
- **Per-plan limits need `use_authentication()` before `use_rate_limiter()`.** In the other order every request is anonymous and gets the fallback limit. That fails safe (the strictest limit), but plans do not apply.
- **Not implemented yet:** `IClaimsTransformation`, policy schemes that pick cookie or bearer per request, and `CookieSecurePolicy` with HTTPS redirection.
