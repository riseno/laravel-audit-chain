//! The `organization` feature: each laravel-organization `Organization` has a chain of its own,
//! beside the application's. Without the feature, the application has one chain, `0`.

use std::future::IntoFuture;

/// The current organization's ID. Its chain is the current one, so none fails closed.
#[cfg(feature = "organization")]
pub(crate) fn organization() -> laravel::Result<i64> {
    laravel_organization::Organization::current()
        .map(|organization| organization.id)
        .ok_or_else(|| laravel_organization::Error::NoCurrentOrganization.into())
}

#[cfg(not(feature = "organization"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "fails without a current organization under the feature"
)]
pub(crate) fn organization() -> laravel::Result<i64> {
    Ok(0)
}

/// Runs `work` on the application's chain: on the central connection, which is another database
/// with a database for each organization, and past row-level security, which hides organization
/// `0`'s rows inside an organization when the application turned it on for the package's tables.
#[cfg(feature = "organization")]
pub(crate) async fn platform<T, F>(work: impl FnOnce() -> F) -> laravel::Result<T>
where
    F: IntoFuture<Output = laravel::Result<T>>,
{
    laravel_organization::central(|| laravel_organization::rls::bypass(work)).await
}

#[cfg(not(feature = "organization"))]
pub(crate) async fn platform<T, F>(work: impl FnOnce() -> F) -> laravel::Result<T>
where
    F: IntoFuture<Output = laravel::Result<T>>,
{
    work().await
}
