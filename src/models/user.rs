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

/// With the `organizations` feature, the user is also laravel-organization's member: without
/// `impl laravel_organization::HasOrganizations for User {}`, the compiler says it's "required for
/// `User` to implement `OrganizationsFeature`".
#[cfg(feature = "organizations")]
#[doc(hidden)]
pub trait OrganizationsFeature: laravel_organization::HasOrganizations {}
#[cfg(feature = "organizations")]
impl<U: laravel_organization::HasOrganizations> OrganizationsFeature for U {}

/// With the `organizations` feature, the user is also laravel-organization's member.
#[cfg(not(feature = "organizations"))]
#[doc(hidden)]
pub trait OrganizationsFeature {}
#[cfg(not(feature = "organizations"))]
impl<U> OrganizationsFeature for U {}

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
pub trait HasWorkOSId: Authenticatable + Model<Key: UserKey> + OrganizationsFeature {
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

    /// Makes the local user for someone WorkOS describes who has no account here yet: on their
    /// first sign-in, or when Directory Sync provisions them. The package decided that no account
    /// is theirs: none has their WorkOS id, and none it may link has their address.
    ///
    /// By default it writes the columns the model has among `workos_id`, `email`, `name`,
    /// `first_name`, `last_name`, `avatar` and `email_verified_at`, straight to the table, so no
    /// model events. Override it, and [`update_from_workos`](Self::update_from_workos), with
    /// `create!` and `update!` when listeners of yours need them:
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: u64, pub name: String, pub email: String, pub avatar: Option<String>, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
    /// use laravel::model::{create, update};
    /// use laravel_workos::{HasWorkOSId, Profile};
    ///
    /// impl HasWorkOSId for User {
    ///     async fn create_from_workos(profile: &Profile) -> laravel::Result<Self> {
    ///         create!(User { name: profile.name(), email: &profile.email, avatar: profile.avatar.clone() }).await
    ///     }
    ///
    ///     async fn update_from_workos(self, profile: &Profile) -> laravel::Result<Self> {
    ///         let mut user = self;
    ///         update!(user { name: profile.name(), email: &profile.email, avatar: profile.avatar.clone() }).await?;
    ///         Ok(user)
    ///     }
    /// }
    /// ```
    ///
    /// Whatever it writes, the package then links the account to the WorkOS user (`workos_id`)
    /// and sets `email_verified_at` as WorkOS verified the address, since those two decide who
    /// signs in to it.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::UserModel`] when the model has a required column a WorkOS user can't
    /// fill, such as a `password` that isn't an `Option`, and when the database refuses a write.
    fn create_from_workos(profile: &Profile) -> impl Future<Output = laravel::Result<Self>> + Send {
        create(profile.clone())
    }

    /// Brings the account the package found for someone WorkOS describes up to date: on each
    /// sign-in, each `user.updated`, and each directory event about them. The package chose the
    /// account: the one with their WorkOS id, or the one their directory linked, else one whose
    /// address WorkOS verified and whose own `email_verified_at` is set, and for a WorkOS user
    /// never one linked to another.
    ///
    /// By default it writes the columns [`create_from_workos`](Self::create_from_workos) writes,
    /// straight to the table. Override both for model events. Whatever it writes, the package
    /// then keeps the account's link and sets or clears `email_verified_at` as WorkOS verified its
    /// new address.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: u64, pub name: String, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
    /// use laravel::model::update;
    /// use laravel_workos::{HasWorkOSId, Profile};
    ///
    /// impl HasWorkOSId for User {
    ///     async fn update_from_workos(self, profile: &Profile) -> laravel::Result<Self> {
    ///         let mut user = self;
    ///         update!(user { name: profile.name(), email: &profile.email }).await?;
    ///         Ok(user)
    ///     }
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the database refuses the write, as when another account has the new address.
    fn update_from_workos(
        self,
        profile: &Profile,
    ) -> impl Future<Output = laravel::Result<Self>> + Send {
        update(self, profile.clone())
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

/// The local user for a person WorkOS describes, found as [`find_for`] finds them and brought up
/// to date with [`HasWorkOSId::update_from_workos`], else made with
/// [`HasWorkOSId::create_from_workos`]; then [`keep`] puts back the link and the verification, so
/// an application's own writes can't link an account the package wouldn't.
pub(crate) async fn sync<U: HasWorkOSId>(profile: Profile) -> laravel::Result<U> {
    if let Some(user) = find_for::<U>(&profile).await? {
        return updated(user, &profile).await;
    }
    // In a savepoint, so a duplicate's failure leaves a transaction around it usable, as
    // PostgreSQL's doesn't stay after a failed statement.
    match db::transaction(async |_| {
        let user = U::create_from_workos(&profile).await?;
        keep(user, None, &profile).await
    })
    .await
    {
        Ok(user) => Ok(user),
        // Another request made them first, as when a sign-in and a webhook arrive at once.
        Err(error) => match find_for::<U>(&profile).await? {
            Some(user) => updated(user, &profile).await,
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

pub(crate) async fn updated<U: HasWorkOSId>(user: U, profile: &Profile) -> laravel::Result<U> {
    let before = (user.workos_id(), text_column(&user, "email"));
    let user = user.update_from_workos(profile).await?;
    keep(user, Some(before), profile).await
}

/// Writes back what decides who signs in to the account, whatever the application's
/// `create_from_workos` or `update_from_workos` wrote: its link, the WorkOS user it had (`before`)
/// or else the profile's, and `email_verified_at`, set when WorkOS verified the address the
/// account has now, and cleared when it just took one nobody verified.
async fn keep<U: HasWorkOSId>(
    user: U,
    before: Option<(Option<String>, Option<String>)>,
    profile: &Profile,
) -> laravel::Result<U> {
    let (linked, previous) = before.unwrap_or_default();
    let link = linked.or_else(|| profile.id.clone());
    let link = (has_column::<U>("workos_id") && user.workos_id() != link).then_some(link);
    let address = text_column(&user, "email").map(|email| email.to_lowercase());
    let verified_at = if has_column::<U>("email_verified_at")
        && address.as_deref() == Some(profile.email.as_str())
    {
        let verified = email_verified(&user);
        let new = previous.is_none_or(|previous| previous.to_lowercase() != profile.email);
        if profile.email_verified && !verified {
            Some(Some(laravel::now().timestamp()))
        } else if !profile.email_verified && verified && new {
            Some(None)
        } else {
            None
        }
    } else {
        None
    };
    if link.is_none() && verified_at.is_none() {
        return Ok(user);
    }
    let mut values = Values::new();
    if let Some(link) = link {
        values = values.set("workos_id", link);
    }
    if let Some(verified_at) = verified_at {
        values = values.set("email_verified_at", verified_at);
    }
    let key = key_of(&user);
    db::table(U::META.table)
        .filter(col(U::META.key.name()).eq(key))
        .update(values)
        .await?;
    Ok(find::<U>(key).await?.unwrap_or(user))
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
/// `dana@acme.example` for `dana@acmé.example`, someone else's address. Read with a lock, so a
/// directory event waits here for a sign-in of the same person on another server to commit, and
/// then reads what it did: MySQL's transactions would otherwise go on with a snapshot from before
/// it, and leave the sign-in's role where the directory's should win.
pub(crate) async fn accounts_with<U: Model>(email: &str) -> laravel::Result<Vec<U>> {
    if !has_column::<U>("email") {
        return Ok(Vec::new());
    }
    let accounts = db::table(U::META.table)
        .filter(col("email").eq(email.to_owned()))
        .lock_for_update()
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

/// The profile's columns that the model has, as [`HasWorkOSId`]'s defaults write them; a new
/// account's `email_verified_at` too, which [`keep`] sets for an existing one.
fn values_of<U: Model>(profile: &Profile, new: bool) -> Values {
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
    if new && profile.email_verified && has_column::<U>("email_verified_at") {
        values = values.set("email_verified_at", now);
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

/// [`HasWorkOSId::create_from_workos`]'s default.
async fn create<U: HasWorkOSId>(profile: Profile) -> laravel::Result<U> {
    let mut values = values_of::<U>(&profile, true);
    if let Some(missing) = U::META.columns.iter().find(|field| {
        field.required && !WRITTEN.contains(&field.name) && field.name != U::META.key.name()
    }) {
        return Err(Error::UserModel(format!(
            "`{}` needs `{}` on every create, which a WorkOS user doesn't have: make the field an `Option` and the column nullable, or implement `HasWorkOSId::create_from_workos` to fill it",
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

/// [`HasWorkOSId::update_from_workos`]'s default.
async fn update<U: HasWorkOSId>(user: U, profile: Profile) -> laravel::Result<U> {
    let key = key_of(&user);
    db::table(U::META.table)
        .filter(col(U::META.key.name()).eq(key))
        .update(values_of::<U>(&profile, false))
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
