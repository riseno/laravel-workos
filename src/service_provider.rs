use std::marker::PhantomData;
use std::pin::Pin;
#[cfg(feature = "organizations")]
use std::sync::Arc;

use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;

use crate::config::CALLBACK;
use crate::console::Prune;
use crate::http::RedirectIfSignedIn;
use crate::models::directory;
use crate::models::user::{accounts_with, email_verified, find, key_of, sync};
use crate::{
    Error, HasWorkOSId, Profile, ValidateSessionWithWorkOS, WorkOS, WorkOSConfig, authenticate,
    login, logout, register, webhook,
};

laravel::db::migrations!(fn migrations = "database/migrations");

type BoxFuture<T> = Pin<Box<dyn Future<Output = laravel::Result<T>> + Send>>;

/// An account's key, and whether its own `email_verified_at` is set.
type Account = (i64, bool);

/// The provider's `choose_owner_using`, which knows the user type.
#[cfg(feature = "organizations")]
pub(crate) type ChooseOwner = Arc<
    dyn Fn(workos::Organization, Vec<laravel_organization::Member>) -> BoxFuture<Option<i64>>
        + Send
        + Sync,
>;

/// Registers WorkOS with the application's user type: the configuration, the `/login`,
/// `/register`, `/authenticate`, `/logout` and `/workos/webhook` routes,
/// [`ValidateSessionWithWorkOS`] on the `web` group, the migrations, the webhook job, and
/// `workos:prune`, daily.
///
/// ```no_run
/// use laravel::Application;
/// use laravel::model;
/// use laravel_workos::WorkOSServiceProvider;
/// # use laravel::model::model;
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
/// # impl laravel_workos::HasWorkOSId for User {}
/// # #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
///
/// Application::configure()
///     .with_providers(|providers| {
///         providers.add(WorkOSServiceProvider::<User>::new());
///     })
///     .with_auth(|auth, _| {
///         // `discover` finds the package's login page, where `Authenticate` sends guests.
///         auth.session::<model::Users<User>>().discover("laravel_workos");
///     });
/// ```
pub struct WorkOSServiceProvider<U> {
    #[cfg(feature = "organizations")]
    group_roles: Vec<(String, String)>,
    #[cfg(feature = "organizations")]
    choose_owner: Option<ChooseOwner>,
    delete_deprovisioned: bool,
    webhooks: bool,
    users: PhantomData<fn() -> U>,
}

impl<U: HasWorkOSId> WorkOSServiceProvider<U> {
    /// The provider, with Directory Sync giving every provisioned member the `member` role and
    /// keeping deprovisioned users, and the package choosing organizations' owners.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_workos::HasWorkOSId for User {}
    /// # #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
    /// let provider = laravel_workos::WorkOSServiceProvider::<User>::new();
    /// ```
    #[must_use]
    pub const fn new() -> Self {
        Self {
            #[cfg(feature = "organizations")]
            group_roles: Vec::new(),
            #[cfg(feature = "organizations")]
            choose_owner: None,
            delete_deprovisioned: false,
            webhooks: true,
            users: PhantomData,
        }
    }

    /// Gives members of the directory group named `group` the laravel-organization role named
    /// `role` in their organization, with the `organizations` feature. The first mapping that
    /// names one of a person's groups decides their role, so list the strongest first; a person in
    /// none gets `member`.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_workos::HasWorkOSId for User {}
    /// # #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
    /// let provider = laravel_workos::WorkOSServiceProvider::<User>::new()
    ///     .group_role("IT Admins", "admin")
    ///     .group_role("Engineering", "member");
    /// ```
    ///
    /// The application doesn't boot when `role` isn't one of laravel-organization's roles, or is
    /// `owner`.
    #[cfg(feature = "organizations")]
    #[must_use]
    pub fn group_role(mut self, group: &str, role: &str) -> Self {
        self.group_roles.push((group.to_owned(), role.to_owned()));
        self
    }

    /// Chooses who owns a WorkOS organization's laravel-organization `Organization`, with the
    /// `organizations` feature, each time it needs an owner: when it's made, or brought back after
    /// everyone left, with `members` the person joining; and when its owner leaves, with `members`
    /// the ones who stay. Return a user's key, the model's own (`u64` or `i64`) or a member's
    /// `user_id`, a member or not, or `None` for the package's choice: the person joining, or the
    /// member with the highest role, and with nobody left the organization is trashed.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_workos::HasWorkOSId for User {}
    /// # impl laravel_organization::HasOrganizations for User {}
    /// // The user WorkOS's metadata names owns the organization, else the package's choice.
    /// let provider = laravel_workos::WorkOSServiceProvider::<User>::new()
    ///     .choose_owner_using(|organization, _members| async move {
    ///         let Some(email) = organization.metadata.get("owner") else {
    ///             return Ok(None);
    ///         };
    ///         Ok(User::first_where(User::email.eq(email)).await?.map(|user| user.id))
    ///     });
    /// ```
    ///
    /// A key with no user is an [`Error::InvalidConfig`], which fails the sign-in or webhook.
    #[cfg(feature = "organizations")]
    #[must_use]
    pub fn choose_owner_using<F, Fut, K>(mut self, choose: F) -> Self
    where
        F: Fn(workos::Organization, Vec<laravel_organization::Member>) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = laravel::Result<Option<K>>> + Send + 'static,
        K: crate::UserKey,
    {
        self.choose_owner = Some(Arc::new(move |organization, members| {
            let chosen = choose(organization, members);
            Box::pin(async move {
                let Some(key) = chosen.await?.map(crate::UserKey::to_i64) else {
                    return Ok(None);
                };
                if find::<U>(key).await?.is_none() {
                    return Err(Error::InvalidConfig(format!(
                        "choose_owner_using chose the user {key}, who doesn't exist: return an existing user's key, or None for the package's choice"
                    ))
                    .into());
                }
                Ok(Some(key))
            })
        }));
        self
    }

    /// Deletes a deprovisioned person's local user too, when Directory Sync made it; a user who
    /// had an account before their directory linked it is kept. Off by default: deprovisioning
    /// takes them out of the organization and keeps the user.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_workos::HasWorkOSId for User {}
    /// # #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
    /// let provider = laravel_workos::WorkOSServiceProvider::<User>::new().delete_deprovisioned_users();
    /// ```
    #[must_use]
    pub const fn delete_deprovisioned_users(mut self) -> Self {
        self.delete_deprovisioned = true;
        self
    }

    /// Turns `/workos/webhook` off, for an application that only signs users in through AuthKit
    /// and never receives webhooks, so production boots without `WORKOS_WEBHOOK_SECRET`.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_workos::HasWorkOSId for User {}
    /// # #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
    /// let provider = laravel_workos::WorkOSServiceProvider::<User>::new().without_webhooks();
    /// ```
    ///
    /// Webhooks are how WorkOS tells the application what changed: without them Directory Sync
    /// never runs, memberships and roles change only when their members sign in, and a session
    /// revoked at WorkOS lasts until its access token's next refresh.
    #[must_use]
    pub const fn without_webhooks(mut self) -> Self {
        self.webhooks = false;
        self
    }
}

impl<U: HasWorkOSId> Default for WorkOSServiceProvider<U> {
    fn default() -> Self {
        Self::new()
    }
}

impl<U: HasWorkOSId> ServiceProvider for WorkOSServiceProvider<U> {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.instance(WorkOS::new(app.config()));
        app.instance(Users::of::<U>());
        app.instance(Provisioning {
            #[cfg(feature = "organizations")]
            group_roles: self.group_roles.clone(),
            #[cfg(feature = "organizations")]
            choose_owner: self.choose_owner.clone(),
            delete_deprovisioned: self.delete_deprovisioned,
        });
        app.migrations().add(migrations());
        // A redirect URL that doesn't work fails at boot; until then, the default's route.
        let callback = app
            .config()
            .section::<WorkOSConfig>()
            .callback_path()
            .unwrap_or_else(|_| CALLBACK.to_owned());
        app.routing().web(move |route| {
            route.middleware(RedirectIfSignedIn).group(|route| {
                route.get("/login", login);
                route.get("/register", register);
            });
            route.get(&callback, authenticate::<U>);
            route.post("/logout", logout::<U>);
        });
        if self.webhooks {
            app.routing().routes(|route| {
                route.post("/workos/webhook", webhook);
            });
        }
        app.middleware().web(|web| {
            web.append(ValidateSessionWithWorkOS);
        });
        app.commands().add::<Prune>();
        app.schedule()
            .command("workos:prune")
            .daily()
            .on_one_runner();
        app.discover(env!("CARGO_CRATE_NAME"));
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let config = app.config();
        let workos = config.section::<WorkOSConfig>();
        if let Some(password) = WorkOSConfig::value(&workos.cookie_password)
            && (password.len() != 64 || !password.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            return Err(Error::InvalidConfig(
                "WORKOS_COOKIE_PASSWORD must be 64 hexadecimal characters: make one with `openssl rand -hex 32`, or leave it unset to derive one from APP_KEY".to_owned(),
            )
            .into());
        }
        workos.callback_path()?;
        if config.app.env.is_production() {
            let webhooks = self
                .webhooks
                .then_some(("WORKOS_WEBHOOK_SECRET", &workos.webhook_secret));
            for (name, value) in [
                ("WORKOS_API_KEY", &workos.api_key),
                ("WORKOS_CLIENT_ID", &workos.client_id),
            ]
            .into_iter()
            .chain(webhooks)
            {
                if WorkOSConfig::value(value).is_none() {
                    return Err(Error::NotConfigured(name).into());
                }
            }
        }
        #[cfg(feature = "organizations")]
        {
            let roles = &config
                .section::<laravel_organization::OrganizationConfig>()
                .roles;
            let assignable = || {
                roles
                    .iter()
                    .filter(|role| **role != laravel_organization::Role::Owner)
                    .map(|role| role.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            if let Some((group, role)) = self.group_roles.iter().find(|(_, role)| {
                !roles.iter().any(|known| {
                    known.name() == role && *known != laravel_organization::Role::Owner
                })
            }) {
                return Err(Error::InvalidConfig(format!(
                    "group_role(\"{group}\", \"{role}\") names a role laravel-organization doesn't have: use one of {}, or add it to OrganizationServiceProvider::roles",
                    assignable()
                ))
                .into());
            }
        }
        Ok(())
    }
}

/// How the package provisions users and organizations, from the provider's builder.
pub(crate) struct Provisioning {
    /// Group names and the roles they give, in the order they decide.
    #[cfg(feature = "organizations")]
    pub(crate) group_roles: Vec<(String, String)>,
    #[cfg(feature = "organizations")]
    pub(crate) choose_owner: Option<ChooseOwner>,
    pub(crate) delete_deprovisioned: bool,
}

/// The application's user type, without its type, for the code that only has a key.
pub(crate) struct Users {
    /// The local user for a profile, made or updated: their key.
    pub(crate) sync: fn(Profile) -> BoxFuture<i64>,
    pub(crate) find_by_workos_id: fn(String) -> BoxFuture<Option<i64>>,
    /// The account with the address.
    pub(crate) find_by_email: fn(String) -> BoxFuture<Option<Account>>,
    /// Brings the account, which a directory of the WorkOS organization linked, up to date through
    /// that link: whether it's still there.
    pub(crate) update: fn(String, i64, Profile) -> BoxFuture<bool>,
    /// Deletes the user as `user.delete()` does, with its model events.
    pub(crate) delete: fn(i64) -> BoxFuture<()>,
    /// Whether the user owns or belongs to an organization that isn't trashed.
    #[cfg(feature = "organizations")]
    pub(crate) in_an_organization: fn(i64) -> BoxFuture<bool>,
    /// Makes the user a member of the organization, which the WorkOS organization of the id is
    /// linked to, with the role, or takes them out with `None`; with `false`, a member keeps the
    /// role they have.
    #[cfg(feature = "organizations")]
    pub(crate) set_member: fn(
        String,
        laravel_organization::Organization,
        i64,
        Option<laravel_organization::Role>,
        bool,
    ) -> BoxFuture<()>,
}

impl Users {
    fn of<U: HasWorkOSId>() -> Self {
        Self {
            sync: |profile| Box::pin(async move { Ok(key_of(&sync::<U>(profile).await?)) }),
            find_by_workos_id: |id| {
                Box::pin(async move { Ok(U::find_by_workos_id(&id).await?.as_ref().map(key_of)) })
            },
            find_by_email: |email| {
                Box::pin(async move {
                    Ok(accounts_with::<U>(&email)
                        .await?
                        .iter()
                        .max_by_key(|user| email_verified(*user))
                        .map(|user| (key_of(user), email_verified(user))))
                })
            },
            update: |organization, key, profile| {
                Box::pin(async move { directory::update::<U>(&organization, key, profile).await })
            },
            delete: |key| {
                Box::pin(async move {
                    match find::<U>(key).await? {
                        Some(user) => laravel::model::__delete(user).await,
                        None => Ok(()),
                    }
                })
            },
            #[cfg(feature = "organizations")]
            in_an_organization: |key| {
                Box::pin(async move {
                    match find::<U>(key).await? {
                        Some(user) => Ok(!user.organizations().await?.is_empty()),
                        None => Ok(false),
                    }
                })
            },
            #[cfg(feature = "organizations")]
            set_member: |workos_id, organization, key, role, change| {
                Box::pin(set_member::<U>(workos_id, organization, key, role, change))
            },
        }
    }
}

/// Makes the user a member of `organization`, which the WorkOS organization `workos_id` is linked
/// to, with `role`, or takes them out with `None`; with `change` false, a member keeps the role
/// they have. An owner who leaves hands the organization to the user `choose_owner_using`
/// chooses, else the member with the highest role, or, with nobody, trashes it; joining a trashed
/// one restores it, with the chosen user, else the joiner, as its owner.
#[cfg(feature = "organizations")]
async fn set_member<U: HasWorkOSId>(
    workos_id: String,
    mut organization: laravel_organization::Organization,
    key: i64,
    role: Option<laravel_organization::Role>,
    change: bool,
) -> laravel::Result<()> {
    use laravel_organization::{Member, OrganizationConfig, Role, Tenant as _};

    use crate::models::organization::{chosen_owner, joining};

    let Some(user) = find::<U>(key).await? else {
        return Ok(());
    };
    let Some(role) = role else {
        if !user.owns(&organization) {
            if user.is_member_of(&organization).await? {
                organization.remove_member(&user).await?;
            }
            return Ok(());
        }
        let staying: Vec<Member> = organization
            .members()
            .await?
            .into_iter()
            .filter(|member| member.user_id != key)
            .collect();
        let roles = laravel::config()
            .section::<OrganizationConfig>()
            .roles
            .clone();
        let rank = |role: &Role| {
            roles
                .iter()
                .position(|known| known == role)
                .unwrap_or(usize::MAX)
        };
        let chosen = chosen_owner(&workos_id, staying.clone()).await?;
        let heir = match chosen.filter(|chosen| *chosen != key) {
            Some(heir) => Some(heir),
            None => staying
                .iter()
                .min_by_key(|member| rank(&member.role))
                .map(|member| member.user_id),
        };
        match heir {
            Some(heir) => {
                if hand_over::<U>(&mut organization, heir).await? {
                    organization.remove_member(&user).await?;
                }
            }
            None => organization.trash().await?,
        }
        return Ok(());
    };
    if organization.trashed() {
        organization.restore().await?;
        if !user.owns(&organization) {
            let previous = organization.owner_id;
            if !user.is_member_of(&organization).await? {
                organization.add_member(&user, role).await?;
            }
            let owner = chosen_owner(&workos_id, vec![joining(key, role)])
                .await?
                .unwrap_or(key);
            hand_over::<U>(&mut organization, owner).await?;
            if owner != previous
                && let Some(previous) = find::<U>(previous).await?
            {
                organization.remove_member(&previous).await?;
            }
        }
        return Ok(());
    }
    if user.owns(&organization) {
        return Ok(());
    }
    match user.role_in(&organization).await? {
        Some(current) if current == role || !change => {}
        Some(_) => {
            organization.update_role(&user, role).await?;
        }
        None => {
            organization.add_member(&user, role).await?;
        }
    }
    Ok(())
}

/// Makes the user `key` the organization's owner, as a member first if they aren't one; `false`
/// when they have no user.
#[cfg(feature = "organizations")]
async fn hand_over<U: HasWorkOSId>(
    organization: &mut laravel_organization::Organization,
    key: i64,
) -> laravel::Result<bool> {
    use laravel_organization::Tenant as _;

    let Some(owner) = find::<U>(key).await? else {
        return Ok(false);
    };
    if !owner.owns(organization) {
        if !owner.is_member_of(organization).await? {
            organization
                .add_member(&owner, crate::models::organization::role_named("member"))
                .await?;
        }
        organization.transfer_ownership(&owner).await?;
    }
    Ok(true)
}
