use laravel::auth::Authenticatable;
use laravel::db::{self, Value, Values, col, values};
use laravel::model::Model;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::Error;

/// The key of a user model: the `u64` that `laravel new` generates, or an `i64`. The package keeps
/// it as an `i64`, as its tables' `user_id` columns and its events do.
///
/// ```
/// use laravel_workos::UserKey;
///
/// assert_eq!(42_u64.to_i64(), 42);
/// assert_eq!(u64::from_i64(42), 42);
/// ```
pub trait UserKey: Copy + Send + Sync + 'static + private::Sealed {
    /// The key as the package keeps it.
    fn to_i64(self) -> i64;

    /// The key the package kept, back as the model's.
    fn from_i64(key: i64) -> Self;
}

impl UserKey for i64 {
    fn to_i64(self) -> i64 {
        self
    }

    fn from_i64(key: i64) -> Self {
        key
    }
}

// A bijection, so a key past `i64::MAX`, which no database's sequence reaches, still names one
// user.
impl UserKey for u64 {
    fn to_i64(self) -> i64 {
        self.cast_signed()
    }

    fn from_i64(key: i64) -> Self {
        key.cast_unsigned()
    }
}

mod private {
    pub trait Sealed {}
    impl Sealed for i64 {}
    impl Sealed for u64 {}
}

/// With the `organizations` feature, the user is also laravel-organization's member.
#[cfg(feature = "organizations")]
#[doc(hidden)]
pub trait Member: laravel_organization::HasOrganizations {}
#[cfg(feature = "organizations")]
impl<U: laravel_organization::HasOrganizations> Member for U {}

/// With the `organizations` feature, the user is also laravel-organization's member.
#[cfg(not(feature = "organizations"))]
#[doc(hidden)]
pub trait Member {}
#[cfg(not(feature = "organizations"))]
impl<U> Member for U {}

/// The application's user, linked to their WorkOS user by the `workos_id` column. Implement it
/// with an empty `impl`:
///
/// ```no_run
/// use laravel::auth::{Authenticatable, RememberToken};
/// use laravel::hash::PasswordHash;
/// use laravel::model::model;
/// use laravel::time::Timestamp;
///
/// #[model]
/// #[derive(Authenticatable)]
/// pub struct User {
///     pub id: u64,
///     pub name: String,
///     pub email: String,
///     pub email_verified_at: Option<Timestamp>,
///     #[serde(skip)]
///     pub password: Option<PasswordHash>,
///     #[serde(skip)]
///     pub remember_token: Option<RememberToken>,
///     pub workos_id: Option<String>,
///     pub avatar: Option<String>,
///     pub created_at: Timestamp,
///     pub updated_at: Timestamp,
/// }
///
/// impl laravel_workos::HasWorkOSId for User {}
/// # #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
/// ```
///
/// With the `organizations` feature, the user is laravel-organization's `HasOrganizations` too.
pub trait HasWorkOSId: Authenticatable + Model<Key: UserKey> + Member {
    /// Their WorkOS user's id, `user_...`: the `workos_id` column. `None` until they sign in,
    /// for a user Directory Sync made.
    ///
    /// ```no_run
    /// # fn example<U: laravel_workos::HasWorkOSId>(user: U) {
    /// if let Some(id) = user.workos_id() {
    ///     println!("WorkOS knows them as {id}");
    /// }
    /// # }
    /// ```
    fn workos_id(&self) -> Option<String> {
        text_column(self, "workos_id")
    }

    /// The user whose WorkOS user is `id`.
    ///
    /// ```no_run
    /// # async fn example<U: laravel_workos::HasWorkOSId>() -> laravel::Result<()> {
    /// let user = U::find_by_workos_id("user_01HXYZ").await?;
    /// # Ok(()) }
    /// ```
    fn find_by_workos_id(id: &str) -> impl Future<Output = laravel::Result<Option<Self>>> + Send {
        find_where::<Self>("workos_id", id.to_owned())
    }

    /// The local user for a person WorkOS describes, made or brought up to date: on each sign-in,
    /// and for each user Directory Sync provisions.
    ///
    /// It finds them by `workos_id`, else by their email when WorkOS says it's verified and the
    /// account's own `email_verified_at` is set (and links them), else creates them; then writes
    /// the columns the model has among `workos_id`, `email`, `name`, `first_name`, `last_name`,
    /// `avatar` and `email_verified_at`. The writes go straight to the table, so they dispatch no
    /// model events; override it with `create!` and `update!` when listeners of your own need them:
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub name: String, pub email: String, pub workos_id: Option<String>, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// use laravel::model::{create, update};
    /// use laravel_workos::{HasWorkOSId, Profile};
    /// # #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
    ///
    /// impl HasWorkOSId for User {
    ///     async fn sync_from_workos(profile: &Profile) -> laravel::Result<Self> {
    ///         if let Some(mut user) = User::first_where(User::email.eq(&profile.email)).await? {
    ///             update!(user { name: profile.name(), workos_id: profile.id.clone() }).await?;
    ///             return Ok(user);
    ///         }
    ///         create!(User { name: profile.name(), email: &profile.email, workos_id: profile.id.clone() }).await
    ///     }
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with [`Error::UserModel`] when the model has a required column a WorkOS user can't
    /// fill, such as a `password` that isn't an `Option`, and when the database refuses a write.
    fn sync_from_workos(profile: &Profile) -> impl Future<Output = laravel::Result<Self>> + Send {
        sync(profile.clone())
    }
}

/// A person as WorkOS describes them: a user of AuthKit, or a directory's user.
///
/// ```
/// use laravel_workos::Profile;
///
/// let profile = Profile {
///     id: Some("user_01".into()),
///     email: "dana@example.com".into(),
///     email_verified: true,
///     first_name: Some("Dana".into()),
///     last_name: Some("Scully".into()),
///     avatar: None,
/// };
/// assert_eq!(profile.name(), "Dana Scully");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    /// Their WorkOS user's id, `user_...`; `None` for a directory's user who hasn't signed in.
    pub id: Option<String>,
    /// Their email address, lowercase.
    pub email: String,
    /// Whether WorkOS verified the address, or the customer's directory vouches for it, on one of
    /// its organization's verified domains.
    pub email_verified: bool,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    /// Their profile picture's URL.
    pub avatar: Option<String>,
}

impl Profile {
    /// Their full name, else the part of their email before the `@`.
    ///
    /// ```
    /// # use laravel_workos::Profile;
    /// let profile = Profile { id: None, email: "dana@example.com".into(), email_verified: true, first_name: None, last_name: None, avatar: None };
    /// assert_eq!(profile.name(), "dana");
    /// ```
    #[must_use]
    pub fn name(&self) -> String {
        let name = [&self.first_name, &self.last_name]
            .into_iter()
            .flatten()
            .map(|part| part.trim())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if name.is_empty() {
            self.email.split('@').next().unwrap_or_default().to_owned()
        } else {
            name
        }
    }

    pub(crate) fn from_user(user: &workos::User) -> Self {
        Self {
            id: Some(user.id.clone()),
            email: user.email.to_lowercase(),
            email_verified: user.email_verified,
            first_name: user.first_name.clone(),
            last_name: user.last_name.clone(),
            avatar: user.profile_picture_url.clone(),
        }
    }

    /// A directory's user, whom their directory vouches for, or `None` without an email.
    pub(crate) fn from_directory(
        email: Option<&str>,
        first_name: Option<&str>,
        last_name: Option<&str>,
    ) -> Option<Self> {
        Some(Self {
            id: None,
            email: email.filter(|email| !email.is_empty())?.to_lowercase(),
            email_verified: true,
            first_name: first_name.map(str::to_owned),
            last_name: last_name.map(str::to_owned),
            avatar: None,
        })
    }
}

/// The table that keeps, for each WorkOS user, the `updated_at` of the data last applied to their
/// local user.
const SYNCED: &str = "workos_users";

/// Records that the WorkOS user `id`'s data as of `at` is applied, unless newer data was: whether
/// it's the newest. WorkOS delivers events in any order, so a late `user.updated` changes nothing.
pub(crate) async fn newest(id: &str, at: Timestamp) -> laravel::Result<bool> {
    let inserted = db::table(SYNCED)
        .insert_or_ignore(values! { id: id, synced_at: at })
        .await?;
    if inserted > 0 {
        return Ok(true);
    }
    let synced_at: Option<Timestamp> = db::table(SYNCED)
        .filter(col("id").eq(id))
        .lock_for_update()
        .value("synced_at")
        .await?;
    if synced_at.is_some_and(|synced_at| synced_at > at) {
        return Ok(false);
    }
    db::table(SYNCED)
        .filter(col("id").eq(id))
        .update(values! { synced_at: at })
        .await?;
    Ok(true)
}

/// The model's text column named `column`, for code that only knows `M: Model`.
pub(crate) fn text_column<M: Model>(model: &M, column: &str) -> Option<String> {
    let field = M::META.columns.iter().find(|field| field.name == column)?;
    match (field.value)(model) {
        Value::Text(Some(text)) => Some(text.into_owned()),
        _ => None,
    }
}

fn has_column<M: Model>(column: &str) -> bool {
    M::META.columns.iter().any(|field| field.name == column)
}

/// The user's key, as the package keeps it.
pub(crate) fn key_of<U: Model<Key: UserKey>>(user: &U) -> i64 {
    U::META.key.get(user).to_i64()
}

pub(crate) async fn find<U: Model<Key: UserKey>>(key: i64) -> laravel::Result<Option<U>> {
    find_where::<U>(U::META.key.name(), key).await
}

async fn find_where<U: Model>(
    column: &'static str,
    value: impl db::IntoExpr + Send + 'static,
) -> laravel::Result<Option<U>> {
    db::table(U::META.table)
        .filter(col(column).eq(value))
        .first::<U>()
        .await
}

async fn sync<U: HasWorkOSId>(profile: Profile) -> laravel::Result<U> {
    if let Some(user) = find_for::<U>(&profile).await? {
        return update(user, &profile).await;
    }
    // In a savepoint, so a duplicate's failure leaves a transaction around it usable, as
    // PostgreSQL's doesn't stay after a failed statement.
    match db::transaction(async |_| create::<U>(&profile).await).await {
        Ok(user) => Ok(user),
        // Another request made them first, as when a sign-in and a webhook arrive at once.
        Err(error) => match find_for::<U>(&profile).await? {
            Some(user) => update(user, &profile).await,
            None if has_column::<U>("email")
                && find_where::<U>("email", profile.email.clone())
                    .await?
                    .is_some() =>
            {
                Err(Error::AccountExists(profile.email).into())
            }
            None => Err(error),
        },
    }
}

/// The user a profile is: by WorkOS id, else by a verified email address, of an account whose own
/// address is verified too, or whoever registered the address first, never verifying it, would
/// share the account with its owner. A WorkOS user never gets an account linked to another WorkOS
/// user by email, which an old address left on the account would otherwise allow; a directory's
/// user, who has no WorkOS id, finds one linked or not.
async fn find_for<U: HasWorkOSId>(profile: &Profile) -> laravel::Result<Option<U>> {
    if let Some(id) = &profile.id
        && let Some(user) = U::find_by_workos_id(id).await?
    {
        return Ok(Some(user));
    }
    if !profile.email_verified {
        return Ok(None);
    }
    Ok(accounts_with::<U>(&profile.email)
        .await?
        .into_iter()
        .find(|user| email_verified(user) && (profile.id.is_none() || user.workos_id().is_none())))
}

/// The accounts whose address is `email`, a lowercase one. The database finds them, and they're
/// compared here too, as a collation that ignores accents, MySQL's default, finds
/// `dana@acme.example` for `dana@acmé.example`, someone else's address.
pub(crate) async fn accounts_with<U: Model>(email: &str) -> laravel::Result<Vec<U>> {
    if !has_column::<U>("email") {
        return Ok(Vec::new());
    }
    let accounts = db::table(U::META.table)
        .filter(col("email").eq(email.to_owned()))
        .get::<U>()
        .await?;
    Ok(accounts
        .into_iter()
        .filter(|user| {
            text_column(user, "email").is_some_and(|found| found.to_lowercase() == email)
        })
        .collect())
}

/// Whether the account's `email_verified_at` is set; never, for a model without one.
pub(crate) fn email_verified<U: Model>(user: &U) -> bool {
    U::META
        .columns
        .iter()
        .find(|field| field.name == "email_verified_at")
        .is_some_and(|field| {
            !matches!(
                (field.value)(user),
                Value::Timestamp(None) | Value::DateTime(None)
            )
        })
}

/// The profile's columns that the model has.
fn values_of<U: Model>(profile: &Profile, existing: Option<&U>) -> Values {
    let mut values = Values::new();
    let now = laravel::now().timestamp();
    if let Some(id) = &profile.id
        && has_column::<U>("workos_id")
    {
        values = values.set("workos_id", id.clone());
    }
    for (column, value) in [
        ("email", Some(profile.email.clone())),
        ("name", Some(profile.name())),
        ("first_name", profile.first_name.clone()),
        ("last_name", profile.last_name.clone()),
        ("avatar", profile.avatar.clone()),
    ] {
        if has_column::<U>(column) {
            values = values.set(column, value);
        }
    }
    if has_column::<U>("email_verified_at") {
        if profile.email_verified && !existing.is_some_and(email_verified) {
            values = values.set("email_verified_at", now);
        }
        // An address WorkOS hasn't verified doesn't keep the verification of the one it replaces.
        let changed = existing.is_some_and(|user| {
            text_column(user, "email").is_none_or(|email| email.to_lowercase() != profile.email)
        });
        if !profile.email_verified && changed {
            values = values.set("email_verified_at", None::<Timestamp>);
        }
    }
    if let Some(stamp) = &U::META.updated_at {
        values = values.set(stamp.name, now);
    }
    values
}

/// The columns [`values_of`] writes, when the model has them.
const WRITTEN: [&str; 7] = [
    "workos_id",
    "email",
    "name",
    "first_name",
    "last_name",
    "avatar",
    "email_verified_at",
];

async fn create<U: HasWorkOSId>(profile: &Profile) -> laravel::Result<U> {
    let mut values = values_of::<U>(profile, None);
    if let Some(missing) = U::META.columns.iter().find(|field| {
        field.required && !WRITTEN.contains(&field.name) && field.name != U::META.key.name()
    }) {
        return Err(Error::UserModel(format!(
            "`{}` needs `{}` on every create, which a WorkOS user doesn't have: make the field an `Option` and the column nullable, or implement `HasWorkOSId::sync_from_workos` to fill it",
            U::META.name, missing.name
        ))
        .into());
    }
    if let Some(stamp) = &U::META.created_at {
        values = values.set(stamp.name, laravel::now().timestamp());
    }
    let key = db::table(U::META.table)
        .insert_get_id(values, U::META.key.name())
        .await?;
    find::<U>(key)
        .await?
        .ok_or_else(|| laravel::Error::msg(format!("the new `{}` {key} disappeared", U::META.name)))
}

async fn update<U: HasWorkOSId>(user: U, profile: &Profile) -> laravel::Result<U> {
    let key = key_of(&user);
    // A user linked already keeps their link, so another WorkOS user with their email can't take
    // the account over.
    let mut profile = profile.clone();
    if user.workos_id().is_some() {
        profile.id = None;
    }
    db::table(U::META.table)
        .filter(col(U::META.key.name()).eq(key))
        .update(values_of(&profile, Some(&user)))
        .await?;
    Ok(find::<U>(key).await?.unwrap_or(user))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_comes_from_its_parts_or_the_email() {
        let mut profile = Profile::from_directory(Some("Dana@Example.com"), Some(" Dana "), None)
            .expect("an email makes a profile");
        assert_eq!(
            (profile.email.as_str(), profile.name()),
            ("dana@example.com", "Dana".to_owned())
        );
        profile.first_name = None;
        assert_eq!(profile.name(), "dana");
        assert!(Profile::from_directory(None, Some("Dana"), None).is_none());
        assert!(Profile::from_directory(Some(""), None, None).is_none());
    }
}
