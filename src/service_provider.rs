use std::marker::PhantomData;
use std::pin::Pin;

use laravel::auth::RedirectIfAuthenticated;
use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;

use crate::console::Prune;
use crate::models::user::{find, key_of};
use crate::{
    Error, HasWorkOSId, Profile, ValidateSessionWithWorkOS, WorkOS, WorkOSConfig, authenticate,
    login, logout, register, webhook,
};

laravel::db::migrations!(fn migrations = "database/migrations");

type BoxFuture<T> = Pin<Box<dyn Future<Output = laravel::Result<T>> + Send>>;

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
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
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
    delete_deprovisioned: bool,
    users: PhantomData<fn() -> U>,
}

impl<U: HasWorkOSId> WorkOSServiceProvider<U> {
    /// The provider, with Directory Sync giving every provisioned member the `member` role and
    /// keeping deprovisioned users.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_workos::HasWorkOSId for User {}
    /// # #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
    /// let provider = laravel_workos::WorkOSServiceProvider::<User>::new();
    /// ```
    #[must_use]
    pub const fn new() -> Self {
        Self {
            #[cfg(feature = "organizations")]
            group_roles: Vec::new(),
            delete_deprovisioned: false,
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
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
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

    /// Deletes a deprovisioned person's local user too, when Directory Sync made it; a user who
    /// had an account before their directory linked it is kept. Off by default: deprovisioning
    /// takes them out of the organization and keeps the user.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
    /// # impl laravel_workos::HasWorkOSId for User {}
    /// # #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
    /// let provider = laravel_workos::WorkOSServiceProvider::<User>::new().delete_deprovisioned_users();
    /// ```
    #[must_use]
    pub const fn delete_deprovisioned_users(mut self) -> Self {
        self.delete_deprovisioned = true;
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
            delete_deprovisioned: self.delete_deprovisioned,
        });
        app.migrations().add(migrations());
        app.routing().web(|route| {
            route.middleware(RedirectIfAuthenticated).group(|route| {
                route.get("/login", login);
                route.get("/register", register);
            });
            route.get("/authenticate", authenticate::<U>);
            route.post("/logout", logout::<U>);
        });
        app.routing().routes(|route| {
            route.post("/workos/webhook", webhook);
        });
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
        if config.app.env.is_production() {
            for (name, value) in [
                ("WORKOS_API_KEY", &workos.api_key),
                ("WORKOS_CLIENT_ID", &workos.client_id),
            ] {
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

/// How Directory Sync provisions, from the provider's builder.
pub(crate) struct Provisioning {
    /// Group names and the roles they give, in the order they decide.
    #[cfg(feature = "organizations")]
    pub(crate) group_roles: Vec<(String, String)>,
    pub(crate) delete_deprovisioned: bool,
}

/// The application's user type, without its type, for the code that only has a key.
pub(crate) struct Users {
    /// The local user for a profile, made or updated: their key.
    pub(crate) sync: fn(Profile) -> BoxFuture<i64>,
    pub(crate) find_by_workos_id: fn(String) -> BoxFuture<Option<i64>>,
    pub(crate) find_by_email: fn(String) -> BoxFuture<Option<i64>>,
    /// Deletes the user as `user.delete()` does, with its model events.
    pub(crate) delete: fn(i64) -> BoxFuture<()>,
    /// Makes the user a member with the role, or takes them out with `None`.
    #[cfg(feature = "organizations")]
    pub(crate) set_member: fn(
        laravel_organization::Organization,
        i64,
        Option<laravel_organization::Role>,
    ) -> BoxFuture<()>,
}

impl Users {
    fn of<U: HasWorkOSId>() -> Self {
        Self {
            sync: |profile| {
                Box::pin(async move { Ok(key_of(&U::sync_from_workos(&profile).await?)) })
            },
            find_by_workos_id: |id| {
                Box::pin(async move { Ok(U::find_by_workos_id(&id).await?.as_ref().map(key_of)) })
            },
            find_by_email: |email| {
                Box::pin(async move {
                    laravel::db::table(U::META.table)
                        .filter(laravel::db::col("email").eq(email))
                        .value(U::META.key.name())
                        .await
                })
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
            set_member: |organization, key, role| {
                Box::pin(set_member::<U>(organization, key, role))
            },
        }
    }
}

/// Makes the user a member of `organization` with `role`, or takes them out with `None`. An
/// owner who leaves hands the organization to the member with the highest role, or, with nobody
/// left, trashes it; joining a trashed one restores it, with the joiner as its owner.
#[cfg(feature = "organizations")]
async fn set_member<U: HasWorkOSId>(
    mut organization: laravel_organization::Organization,
    key: i64,
    role: Option<laravel_organization::Role>,
) -> laravel::Result<()> {
    use laravel_organization::{OrganizationConfig, Role, Tenant as _};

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
        let heir = organization
            .members()
            .await?
            .into_iter()
            .filter(|member| member.user_id != key && member.role != Role::Owner)
            .min_by_key(|member| rank(&member.role));
        match heir {
            Some(heir) => {
                if let Some(heir) = find::<U>(heir.user_id).await? {
                    organization.transfer_ownership(&heir).await?;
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
            let previous = find::<U>(organization.owner_id).await?;
            if !user.is_member_of(&organization).await? {
                organization.add_member(&user, role).await?;
            }
            organization.transfer_ownership(&user).await?;
            if let Some(previous) = previous {
                organization.remove_member(&previous).await?;
            }
        }
        return Ok(());
    }
    if user.owns(&organization) {
        return Ok(());
    }
    match user.role_in(&organization).await? {
        Some(current) if current == role => {}
        Some(_) => {
            organization.update_role(&user, role).await?;
        }
        None => {
            organization.add_member(&user, role).await?;
        }
    }
    Ok(())
}
