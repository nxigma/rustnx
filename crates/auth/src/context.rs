//! `RequestContext` shortcuts for the authentication service (ASP.NET Core's
//! `HttpContext.SignInAsync`, `ChallengeAsync`, and so on).

use std::future::Future;
use std::sync::Arc;

use rustnx_web::{RequestContext, WebError, WebResponse, WebResult};

use crate::claims::ClaimsPrincipal;
use crate::scheme::{AuthenticationResult, AuthenticationService};
use crate::ticket::{AuthenticationProperties, AuthenticationTicket};

/// Runs [`AuthenticationService`] operations for the current request.
///
/// Each method resolves the service from the request's services and fails when
/// `add_authentication()` was not called. Cookies written by `sign_in` / `sign_out` are added to
/// whatever response the endpoint finally returns, so an endpoint can sign in and still answer
/// with its own redirect or JSON.
pub trait AuthenticationContextExt {
    /// Authenticates with `scheme`, or the default authenticate scheme when `None`.
    fn authenticate_with_scheme<'a>(
        &'a self,
        scheme: Option<&'a str>,
    ) -> impl Future<Output = WebResult<AuthenticationResult>> + Send + 'a;

    /// Challenges with the default challenge scheme.
    fn challenge<'a>(
        &'a self,
        properties: &'a AuthenticationProperties,
    ) -> impl Future<Output = WebResult<WebResponse>> + Send + 'a;

    /// Challenges with `scheme`.
    fn challenge_with_scheme<'a>(
        &'a self,
        scheme: &'a str,
        properties: &'a AuthenticationProperties,
    ) -> impl Future<Output = WebResult<WebResponse>> + Send + 'a;

    /// Forbids with the default forbid scheme.
    fn forbid<'a>(
        &'a self,
        properties: &'a AuthenticationProperties,
    ) -> impl Future<Output = WebResult<WebResponse>> + Send + 'a;

    /// Forbids with `scheme`.
    fn forbid_with_scheme<'a>(
        &'a self,
        scheme: &'a str,
        properties: &'a AuthenticationProperties,
    ) -> impl Future<Output = WebResult<WebResponse>> + Send + 'a;

    /// Signs `principal` in with the default sign-in scheme.
    fn sign_in(
        &self,
        principal: ClaimsPrincipal,
        properties: AuthenticationProperties,
    ) -> impl Future<Output = WebResult<WebResponse>> + Send + '_;

    /// Signs `principal` in with `scheme`.
    fn sign_in_with_scheme<'a>(
        &'a self,
        scheme: &'a str,
        principal: ClaimsPrincipal,
        properties: AuthenticationProperties,
    ) -> impl Future<Output = WebResult<WebResponse>> + Send + 'a;

    /// Signs out with the default sign-out scheme.
    fn sign_out<'a>(
        &'a self,
        properties: &'a AuthenticationProperties,
    ) -> impl Future<Output = WebResult<WebResponse>> + Send + 'a;

    /// Signs out with `scheme`.
    fn sign_out_with_scheme<'a>(
        &'a self,
        scheme: &'a str,
        properties: &'a AuthenticationProperties,
    ) -> impl Future<Output = WebResult<WebResponse>> + Send + 'a;

    /// Returns a token the default authenticate scheme stored (ASP.NET Core's `GetTokenAsync`),
    /// such as JWT bearer's `access_token` with `save_token`.
    fn get_token<'a>(
        &'a self,
        name: &'a str,
    ) -> impl Future<Output = WebResult<Option<String>>> + Send + 'a;

    /// Returns a token `scheme` stored.
    fn get_token_with_scheme<'a>(
        &'a self,
        scheme: &'a str,
        name: &'a str,
    ) -> impl Future<Output = WebResult<Option<String>>> + Send + 'a;
}

pub(crate) fn service(context: &RequestContext) -> WebResult<Arc<AuthenticationService>> {
    context
        .services()
        .get_optional::<AuthenticationService>()?
        .ok_or_else(|| {
            WebError::Internal(
                "authentication is not configured; call services().add_authentication()"
                    .to_string(),
            )
        })
}

fn ticket(
    principal: ClaimsPrincipal,
    properties: AuthenticationProperties,
) -> AuthenticationTicket {
    AuthenticationTicket::with_principal(principal).with_properties(properties)
}

impl AuthenticationContextExt for RequestContext {
    async fn authenticate_with_scheme<'a>(
        &'a self,
        scheme: Option<&'a str>,
    ) -> WebResult<AuthenticationResult> {
        service(self)?.authenticate_with_scheme(self, scheme).await
    }

    async fn challenge<'a>(
        &'a self,
        properties: &'a AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        service(self)?.challenge(self, properties).await
    }

    async fn challenge_with_scheme<'a>(
        &'a self,
        scheme: &'a str,
        properties: &'a AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        service(self)?
            .challenge_with_scheme(self, Some(scheme), properties)
            .await
    }

    async fn forbid<'a>(
        &'a self,
        properties: &'a AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        service(self)?.forbid(self, properties).await
    }

    async fn forbid_with_scheme<'a>(
        &'a self,
        scheme: &'a str,
        properties: &'a AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        service(self)?
            .forbid_with_scheme(self, Some(scheme), properties)
            .await
    }

    async fn sign_in(
        &self,
        principal: ClaimsPrincipal,
        properties: AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        service(self)?
            .sign_in(self, ticket(principal, properties))
            .await
    }

    async fn sign_in_with_scheme<'a>(
        &'a self,
        scheme: &'a str,
        principal: ClaimsPrincipal,
        properties: AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        service(self)?
            .sign_in_with_scheme(self, Some(scheme), ticket(principal, properties))
            .await
    }

    async fn sign_out<'a>(
        &'a self,
        properties: &'a AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        service(self)?.sign_out(self, properties).await
    }

    async fn sign_out_with_scheme<'a>(
        &'a self,
        scheme: &'a str,
        properties: &'a AuthenticationProperties,
    ) -> WebResult<WebResponse> {
        service(self)?
            .sign_out_with_scheme(self, Some(scheme), properties)
            .await
    }

    async fn get_token<'a>(&'a self, name: &'a str) -> WebResult<Option<String>> {
        let result = self.authenticate_with_scheme(None).await?;
        Ok(result
            .properties()
            .and_then(|properties| properties.get_token(name))
            .map(str::to_owned))
    }

    async fn get_token_with_scheme<'a>(
        &'a self,
        scheme: &'a str,
        name: &'a str,
    ) -> WebResult<Option<String>> {
        let result = self.authenticate_with_scheme(Some(scheme)).await?;
        Ok(result
            .properties()
            .and_then(|properties| properties.get_token(name))
            .map(str::to_owned))
    }
}
