//! Information about the server itself.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The answer of `GET /api/info`, which needs no login. Not in the official docs;
/// Ruqola uses it to read the server version.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerInfo {
    /// e.g. "7.10.0"; some servers send only "8.9".
    pub version: String,
}

impl ServerInfo {
    /// Whether the server is `major.minor` or newer. A version that can't be
    /// read counts as new enough: better to try than to warn for nothing.
    pub fn is_at_least(&self, major: u32, minor: u32) -> bool {
        version_numbers(&self.version).is_none_or(|(m, n)| (m, n) >= (major, minor))
    }
}

/// The first two numbers of a version like "8.9.2" (or "8.9"), if it has them.
fn version_numbers(version: &str) -> Option<(u32, u32)> {
    let mut numbers = version.trim().split('.').map(|part| {
        // "0-rc.1", "0 (dummy)": the digits it starts with.
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    });
    Some((numbers.next()??, numbers.next().flatten().unwrap_or(0)))
}

/// One of the settings anyone may read, from [`crate::Client::public_settings`].
/// Their values are of many shapes: text, numbers, flags, or objects (an
/// uploaded logo is `{"url": ..., "defaultUrl": ...}`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PublicSetting {
    /// e.g. `Site_Name`.
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(default)]
    pub value: Value,
}

#[derive(Deserialize)]
pub(crate) struct PublicSettingsResponse {
    pub settings: Vec<PublicSetting>,
}

/// How a server lets people in, from its public settings: what a login
/// screen should offer before anyone has logged in. From
/// [`crate::Client::login_options`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginOptions {
    /// Whether to log in with a username and password at all; servers using
    /// only single sign-on turn it off (`Accounts_ShowFormLogin`).
    pub password_form: bool,
    /// Whether a forgotten password can be reset by email (`Accounts_PasswordReset`).
    pub password_reset: bool,
    /// Who may make an account (`Accounts_RegistrationForm`).
    pub sign_up: SignUp,
    /// The admin's words for when sign-ups are off, if any
    /// (`Accounts_RegistrationForm_LinkReplacementText`).
    pub sign_up_off_text: Option<String>,
    /// A sign-up needs a display name (`Accounts_RequireNameForSignUp`).
    pub name_required: bool,
    /// A sign-up form should ask for the password twice
    /// (`Accounts_RequirePasswordConfirmation`); the server doesn't check.
    pub confirm_password: bool,
    /// New accounts wait for an admin's approval (`Accounts_ManuallyApproveNewUsers`);
    /// a sign-up may say why it wants one.
    pub manual_approval: bool,
    /// New accounts must confirm their email address before logging in
    /// (`Accounts_EmailVerification`).
    pub email_verification: bool,
    /// Whether single sign-on runs the server-side ("modern") OAuth flow,
    /// the one that can hand a login to an app (`Accounts_OAuth_Use_Modern_Flow`,
    /// 8.7 to 8.x). `None` when the server doesn't have the setting: older
    /// than 8.7, or 9.0 and newer, where it's the only flow. See
    /// [`LoginOptions::single_sign_on_reaches_apps`].
    pub oauth_modern_flow: Option<bool>,
}

impl LoginOptions {
    /// The settings to ask [`crate::Client::public_settings`] for.
    pub const SETTINGS: &[&str] = &[
        "Accounts_ShowFormLogin",
        "Accounts_PasswordReset",
        "Accounts_RegistrationForm",
        "Accounts_RegistrationForm_LinkReplacementText",
        "Accounts_RequireNameForSignUp",
        "Accounts_RequirePasswordConfirmation",
        "Accounts_ManuallyApproveNewUsers",
        "Accounts_EmailVerification",
        "Accounts_OAuth_Use_Modern_Flow",
    ];

    /// From those settings. One the server didn't send (an older server, say)
    /// takes the server's default.
    pub fn from_settings(settings: &[PublicSetting]) -> Self {
        let value = |id: &str| settings.iter().find(|s| s.id == id).map(|s| &s.value);
        let flag = |id: &str, default: bool| value(id).and_then(Value::as_bool).unwrap_or(default);
        Self {
            password_form: flag("Accounts_ShowFormLogin", true),
            password_reset: flag("Accounts_PasswordReset", true),
            sign_up: match value("Accounts_RegistrationForm").and_then(Value::as_str) {
                Some("Disabled") => SignUp::Off,
                Some("Secret URL") => SignUp::SecretLink,
                _ => SignUp::Open,
            },
            sign_up_off_text: value("Accounts_RegistrationForm_LinkReplacementText")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned),
            name_required: flag("Accounts_RequireNameForSignUp", true),
            confirm_password: flag("Accounts_RequirePasswordConfirmation", true),
            manual_approval: flag("Accounts_ManuallyApproveNewUsers", false),
            email_verification: flag("Accounts_EmailVerification", false),
            oauth_modern_flow: value("Accounts_OAuth_Use_Modern_Flow").and_then(Value::as_bool),
        }
    }

    /// Whether this server's single sign-on can hand the login to an app
    /// (see [`crate::Client::single_sign_on_url`]), given its version (from
    /// [`crate::Client::server_info`]). Only the server-side OAuth flow does:
    /// from 8.7 where its admin turned it on, always from 9.0. Older flows
    /// keep the login in the browser's page.
    pub fn single_sign_on_reaches_apps(&self, version: &str) -> bool {
        match self.oauth_modern_flow {
            Some(on) => on,
            None => version_numbers(version).is_some_and(|(major, _)| major >= 9),
        }
    }
}

/// What a server lets you change about your own account, from its public
/// settings: for an account page to offer only what works. From
/// [`crate::Client::account_options`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct AccountOptions {
    /// Your display name (`Accounts_AllowRealNameChange`).
    pub change_name: bool,
    /// Your username (`Accounts_AllowUsernameChange`).
    pub change_username: bool,
    /// Your email address (`Accounts_AllowEmailChange`).
    pub change_email: bool,
    /// Your bio and nickname: the rest of the profile.
    pub change_profile: bool,
    /// Your password (`Accounts_AllowPasswordChange`).
    pub change_password: bool,
    /// Your picture (`Accounts_AllowUserAvatarChange`).
    pub change_avatar: bool,
    /// Deleting your own account (`Accounts_AllowDeleteOwnAccount`).
    pub delete_account: bool,
    /// Asking for a copy of your data (`UserData_EnableDownload`).
    pub download_data: bool,
    /// 2FA with an authenticator app (`Accounts_TwoFactorAuthentication_By_TOTP_Enabled`,
    /// under `Accounts_TwoFactorAuthentication_Enabled`).
    pub two_factor_app: bool,
    /// 2FA with codes by email (`Accounts_TwoFactorAuthentication_By_Email_Enabled`,
    /// likewise).
    pub two_factor_email: bool,
}

impl AccountOptions {
    /// The settings to ask [`crate::Client::public_settings`] for.
    pub const SETTINGS: &[&str] = &[
        "Accounts_AllowUserProfileChange",
        "Accounts_AllowRealNameChange",
        "Accounts_AllowUsernameChange",
        "Accounts_AllowEmailChange",
        "Accounts_AllowPasswordChange",
        "Accounts_AllowUserAvatarChange",
        "Accounts_AllowDeleteOwnAccount",
        "UserData_EnableDownload",
        "Accounts_TwoFactorAuthentication_Enabled",
        "Accounts_TwoFactorAuthentication_By_TOTP_Enabled",
        "Accounts_TwoFactorAuthentication_By_Email_Enabled",
    ];

    /// From those settings. One the server didn't send takes the server's
    /// default. `Accounts_AllowUserProfileChange` off turns the whole profile
    /// off (name, username, email, bio, nickname), as in the web client.
    pub fn from_settings(settings: &[PublicSetting]) -> Self {
        let flag = |id: &str, default: bool| {
            settings
                .iter()
                .find(|s| s.id == id)
                .and_then(|s| s.value.as_bool())
                .unwrap_or(default)
        };
        let profile = flag("Accounts_AllowUserProfileChange", true);
        let two_factor = flag("Accounts_TwoFactorAuthentication_Enabled", true);
        Self {
            change_name: profile && flag("Accounts_AllowRealNameChange", true),
            change_username: profile && flag("Accounts_AllowUsernameChange", true),
            change_email: profile && flag("Accounts_AllowEmailChange", true),
            change_profile: profile,
            change_password: flag("Accounts_AllowPasswordChange", true),
            change_avatar: flag("Accounts_AllowUserAvatarChange", true),
            delete_account: flag("Accounts_AllowDeleteOwnAccount", false),
            download_data: flag("UserData_EnableDownload", true),
            two_factor_app: two_factor
                && flag("Accounts_TwoFactorAuthentication_By_TOTP_Enabled", true),
            two_factor_email: two_factor
                && flag("Accounts_TwoFactorAuthentication_By_Email_Enabled", true),
        }
    }
}

/// A single sign-on service a server offers on its login page (GitHub,
/// Google, or one its admin set up), from [`crate::Client::login_services`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginService {
    /// The server's name for it, as in its addresses: `github`, `google`, a
    /// custom one's (`mock`).
    pub service: String,
    /// The button's text: the admin's, or one made from the name ("GitHub").
    pub label: String,
    /// The button's colors as the admin set them (CSS, e.g. `#1d74f5`), if any.
    pub button_color: Option<String>,
    pub label_color: Option<String>,
}

/// Which kind of app a single sign-on hands its login to, as a
/// `rocketchat://auth` link: the server words its page for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginClient {
    Desktop,
    Mobile,
}

impl LoginClient {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            LoginClient::Desktop => "desktop",
            LoginClient::Mobile => "mobile",
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct LoginServicesResponse {
    pub services: Vec<RawLoginService>,
}

/// As `settings.oauth` sends one: built-in services leave most fields out.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawLoginService {
    service: String,
    #[serde(default)]
    button_label_text: String,
    #[serde(default)]
    button_color: String,
    #[serde(default)]
    button_label_color: String,
    #[serde(default = "shown")]
    pub show_button: bool,
}

fn shown() -> bool {
    true
}

impl From<RawLoginService> for LoginService {
    fn from(raw: RawLoginService) -> Self {
        let text = |text: String| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
        LoginService {
            label: text(raw.button_label_text).unwrap_or_else(|| service_name(&raw.service)),
            button_color: text(raw.button_color),
            label_color: text(raw.button_label_color),
            service: raw.service,
        }
    }
}

/// A service's name as people write it: "GitHub" for `github`.
fn service_name(service: &str) -> String {
    match service.to_ascii_lowercase().as_str() {
        "github" => "GitHub".into(),
        "github_enterprise" => "GitHub Enterprise".into(),
        "gitlab" => "GitLab".into(),
        "linkedin" => "LinkedIn".into(),
        "wordpress" => "WordPress".into(),
        _ => service
            .split(['_', '-'])
            .filter(|word| !word.is_empty())
            .map(|word| {
                let mut letters = word.chars();
                letters
                    .next()
                    .map(|first| first.to_uppercase().chain(letters).collect::<String>())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Who may make an account on a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignUp {
    /// Anyone, with [`crate::Client::sign_up`].
    Open,
    /// Nobody: the admin makes accounts.
    Off,
    /// Only through a secret link from the admin, in a browser: the server
    /// (8.0) refuses the secret over REST, so `sign_up` can't do it.
    SecretLink,
}

/// The rules a new password must follow, from [`crate::Client::password_policy`].
/// No rules when the server has none (its default).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PasswordPolicy {
    pub rules: Vec<PasswordRule>,
}

/// One rule of a [`PasswordPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasswordRule {
    /// At least this many characters.
    MinLength(u32),
    /// At most this many characters.
    MaxLength(u32),
    /// No character more than this many times in a row.
    MaxRepeats(u32),
    /// A lowercase letter, a to z.
    Lowercase,
    /// An uppercase letter, A to Z.
    Uppercase,
    /// A digit, 0 to 9.
    Number,
    /// Something other than a to z, A to Z and 0 to 9.
    Special,
    /// A rule newer than this library, by the server's name for it.
    Unknown(String),
}

impl PasswordRule {
    /// Whether `password` follows this rule, checked as the server does.
    /// `None` for an unknown rule: only the server can tell.
    pub fn is_met(&self, password: &str) -> Option<bool> {
        // The server counts in JavaScript's UTF-16 units.
        let length = password.encode_utf16().count() as u32;
        Some(match self {
            Self::MinLength(min) => length >= *min,
            Self::MaxLength(max) => length <= *max,
            Self::MaxRepeats(max) => longest_run(password) <= *max as usize,
            Self::Lowercase => password.chars().any(|c| c.is_ascii_lowercase()),
            Self::Uppercase => password.chars().any(|c| c.is_ascii_uppercase()),
            Self::Number => password.chars().any(|c| c.is_ascii_digit()),
            Self::Special => password.chars().any(|c| !c.is_ascii_alphanumeric()),
            Self::Unknown(_) => return None,
        })
    }
}

/// The most times one character comes in a row.
fn longest_run(text: &str) -> usize {
    let mut longest = 0;
    let mut run = 0;
    let mut previous = None;
    for c in text.chars() {
        run = if previous == Some(c) { run + 1 } else { 1 };
        longest = longest.max(run);
        previous = Some(c);
    }
    longest
}

/// The answer of `GET /api/v1/pw.getPolicy`, e.g. `{"enabled": true, "policy":
/// [["get-password-policy-minLength", {"minLength": 7}], ...]}`.
#[derive(Deserialize)]
pub(crate) struct PasswordPolicyResponse {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    policy: Vec<Vec<Value>>,
}

impl From<PasswordPolicyResponse> for PasswordPolicy {
    fn from(response: PasswordPolicyResponse) -> Self {
        if !response.enabled {
            return Self::default();
        }
        let number = |entry: &[Value], key: &str| {
            entry
                .get(1)
                .and_then(|params| params[key].as_u64())
                .unwrap_or(0) as u32
        };
        let names: Vec<&str> = response
            .policy
            .iter()
            .filter_map(|entry| entry.first()?.as_str())
            .collect();
        let mut rules = Vec::new();
        for entry in &response.policy {
            let Some(name) = entry.first().and_then(Value::as_str) else {
                continue;
            };
            let name = name.strip_prefix("get-password-policy-").unwrap_or(name);
            rules.push(match name {
                "minLength" => PasswordRule::MinLength(number(entry, "minLength")),
                "maxLength" => PasswordRule::MaxLength(number(entry, "maxLength")),
                // The rule is `forbidRepeatingCharacters`, its limit a separate
                // entry, which the server sends even when the rule is off.
                "forbidRepeatingCharacters" => continue,
                "forbidRepeatingCharactersCount" => {
                    if !names.contains(&"get-password-policy-forbidRepeatingCharacters") {
                        continue;
                    }
                    PasswordRule::MaxRepeats(number(entry, "forbidRepeatingCharactersCount"))
                }
                "mustContainAtLeastOneLowercase" => PasswordRule::Lowercase,
                "mustContainAtLeastOneUppercase" => PasswordRule::Uppercase,
                "mustContainAtLeastOneNumber" => PasswordRule::Number,
                "mustContainAtLeastOneSpecialCharacter" => PasswordRule::Special,
                other => PasswordRule::Unknown(other.to_owned()),
            });
        }
        Self { rules }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn login_options_from_settings() {
        // As 8.0 sends them, sign-ups off.
        let settings: Vec<PublicSetting> = serde_json::from_value(json!([
            { "_id": "Accounts_ShowFormLogin", "value": true },
            { "_id": "Accounts_PasswordReset", "value": false },
            { "_id": "Accounts_RegistrationForm", "value": "Disabled" },
            { "_id": "Accounts_RegistrationForm_LinkReplacementText",
              "value": "New user registration is currently disabled" },
            { "_id": "Accounts_ManuallyApproveNewUsers", "value": true },
        ]))
        .unwrap();

        let options = LoginOptions::from_settings(&settings);

        assert!(options.password_form);
        assert!(!options.password_reset);
        assert_eq!(options.sign_up, SignUp::Off);
        assert_eq!(
            options.sign_up_off_text.as_deref(),
            Some("New user registration is currently disabled")
        );
        assert!(options.manual_approval);
        // Not sent: the server's defaults.
        assert!(options.name_required);
        assert!(!options.email_verification);
    }

    #[test]
    fn account_options() {
        let setting = |id: &str, value: bool| PublicSetting {
            id: id.into(),
            value: Value::Bool(value),
        };
        // Nothing sent: the server's defaults.
        let defaults = AccountOptions::from_settings(&[]);
        assert!(defaults.change_name && defaults.change_password && !defaults.delete_account);
        // The profile off takes the name, username and email with it, not
        // the password.
        let off = AccountOptions::from_settings(&[
            setting("Accounts_AllowUserProfileChange", false),
            setting("Accounts_AllowRealNameChange", true),
            setting("Accounts_AllowDeleteOwnAccount", true),
        ]);
        assert!(!off.change_name && !off.change_username && !off.change_email);
        assert!(off.change_password && off.delete_account);
        // 2FA off as a whole takes both kinds with it.
        assert!(defaults.two_factor_app && defaults.two_factor_email);
        let no_2fa = AccountOptions::from_settings(&[
            setting("Accounts_TwoFactorAuthentication_Enabled", false),
            setting("Accounts_TwoFactorAuthentication_By_TOTP_Enabled", true),
        ]);
        assert!(!no_2fa.two_factor_app && !no_2fa.two_factor_email);
        let email_only = AccountOptions::from_settings(&[setting(
            "Accounts_TwoFactorAuthentication_By_TOTP_Enabled",
            false,
        )]);
        assert!(!email_only.two_factor_app && email_only.two_factor_email);
    }

    #[test]
    fn single_sign_on_reaches_apps_by_flow_and_version() {
        let with = |flow: Option<bool>| {
            let settings: Vec<PublicSetting> = match flow {
                Some(on) => serde_json::from_value(
                    json!([{ "_id": "Accounts_OAuth_Use_Modern_Flow", "value": on }]),
                )
                .unwrap(),
                None => Vec::new(),
            };
            LoginOptions::from_settings(&settings)
        };
        // 8.7 to 8.x: the admin's choice.
        assert!(with(Some(true)).single_sign_on_reaches_apps("8.9"));
        assert!(!with(Some(false)).single_sign_on_reaches_apps("8.9.2"));
        // No such setting: too old, or 9.0 and newer, where it's the only flow.
        assert!(!with(None).single_sign_on_reaches_apps("8.0.1"));
        assert!(with(None).single_sign_on_reaches_apps("9.0"));
        assert!(with(None).single_sign_on_reaches_apps("10.1.0"));
        assert!(!with(None).single_sign_on_reaches_apps("nonsense"));
    }

    #[test]
    fn server_versions() {
        let info = |version: &str| ServerInfo {
            version: version.into(),
        };
        assert!(info("8.9.2").is_at_least(8, 7));
        assert!(info("8.7").is_at_least(8, 7));
        assert!(info("10.0.0").is_at_least(8, 7));
        assert!(info("9.0.0-rc.1").is_at_least(8, 7));
        assert!(!info("8.0.1").is_at_least(8, 7));
        assert!(!info("7.10.0 (dummy)").is_at_least(8, 7));
        assert!(!info("8").is_at_least(8, 7));
        // Unreadable: not warned about.
        assert!(info("").is_at_least(8, 7));
        assert!(info("develop").is_at_least(8, 7));
    }

    #[test]
    fn parses_login_services() {
        // From 8.9: a custom service, and a built-in one's sparse entry.
        let response: LoginServicesResponse = serde_json::from_value(json!({
            "services": [
                { "_id": "a", "service": "mock", "custom": true,
                  "buttonLabelText": "Log in with Mock SSO", "buttonColor": "#1d74f5",
                  "buttonLabelColor": "#FFFFFF", "showButton": true },
                { "_id": "b", "service": "github_enterprise" },
                { "_id": "c", "service": "hidden", "showButton": false },
            ],
            "success": true
        }))
        .unwrap();

        let services: Vec<LoginService> = response
            .services
            .into_iter()
            .filter(|service| service.show_button)
            .map(Into::into)
            .collect();

        assert_eq!(
            services,
            [
                LoginService {
                    service: "mock".into(),
                    label: "Log in with Mock SSO".into(),
                    button_color: Some("#1d74f5".into()),
                    label_color: Some("#FFFFFF".into()),
                },
                LoginService {
                    service: "github_enterprise".into(),
                    label: "GitHub Enterprise".into(),
                    button_color: None,
                    label_color: None,
                },
            ]
        );
        assert_eq!(service_name("my-company_sso"), "My Company Sso");
    }

    #[test]
    fn secret_link_sign_up() {
        let settings: Vec<PublicSetting> = serde_json::from_value(json!([
            { "_id": "Accounts_RegistrationForm", "value": "Secret URL" },
            { "_id": "Accounts_RegistrationForm_LinkReplacementText", "value": "  " },
        ]))
        .unwrap();

        let options = LoginOptions::from_settings(&settings);

        assert_eq!(options.sign_up, SignUp::SecretLink);
        assert_eq!(options.sign_up_off_text, None);
    }

    #[test]
    fn parses_password_policy() {
        // From 8.0 with every rule on.
        let response: PasswordPolicyResponse = serde_json::from_value(json!({
            "enabled": true,
            "policy": [
                ["get-password-policy-minLength", { "minLength": 7 }],
                ["get-password-policy-maxLength", { "maxLength": 64 }],
                ["get-password-policy-forbidRepeatingCharacters"],
                ["get-password-policy-forbidRepeatingCharactersCount",
                 { "forbidRepeatingCharactersCount": 3 }],
                ["get-password-policy-mustContainAtLeastOneLowercase"],
                ["get-password-policy-mustContainAtLeastOneUppercase"],
                ["get-password-policy-mustContainAtLeastOneNumber"],
                ["get-password-policy-mustContainAtLeastOneSpecialCharacter"],
                ["get-password-policy-somethingNew"]
            ],
            "success": true
        }))
        .unwrap();

        let policy = PasswordPolicy::from(response);

        assert_eq!(
            policy.rules,
            [
                PasswordRule::MinLength(7),
                PasswordRule::MaxLength(64),
                PasswordRule::MaxRepeats(3),
                PasswordRule::Lowercase,
                PasswordRule::Uppercase,
                PasswordRule::Number,
                PasswordRule::Special,
                PasswordRule::Unknown("somethingNew".into()),
            ]
        );
    }

    #[test]
    fn no_password_policy() {
        let response: PasswordPolicyResponse =
            serde_json::from_value(json!({ "enabled": false, "policy": [], "success": true }))
                .unwrap();

        assert!(PasswordPolicy::from(response).rules.is_empty());
    }

    #[test]
    fn repeats_limit_only_with_its_rule() {
        let response: PasswordPolicyResponse = serde_json::from_value(json!({
            "enabled": true,
            "policy": [["get-password-policy-forbidRepeatingCharactersCount",
                        { "forbidRepeatingCharactersCount": 3 }]]
        }))
        .unwrap();

        assert!(PasswordPolicy::from(response).rules.is_empty());
    }

    #[test]
    fn checks_passwords_like_the_server() {
        assert_eq!(PasswordRule::MinLength(7).is_met("Passw0r"), Some(true));
        assert_eq!(PasswordRule::MinLength(7).is_met("short"), Some(false));
        assert_eq!(PasswordRule::MaxRepeats(3).is_met("aaab"), Some(true));
        assert_eq!(PasswordRule::MaxRepeats(3).is_met("aaaab"), Some(false));
        assert_eq!(PasswordRule::Uppercase.is_met("abcÉ"), Some(false));
        assert_eq!(PasswordRule::Special.is_met("abc é"), Some(true));
        assert_eq!(PasswordRule::Special.is_met("abc123"), Some(false));
        assert_eq!(PasswordRule::Unknown("x".into()).is_met("abc"), None);
    }

    #[test]
    fn parses_server_info() {
        let info: ServerInfo =
            serde_json::from_value(json!({ "success": true, "version": "7.10.0" })).unwrap();

        assert_eq!(info.version, "7.10.0");
    }
}
