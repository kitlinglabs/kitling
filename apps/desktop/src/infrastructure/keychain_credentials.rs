//! Platform credential storage: the hosted account's bearer tokens and the GitHub user token,
//! each in its own Keychain item.

use desktop_app::account::{CredentialStore, CredentialStoreError};

/// One generic-password item in the login Keychain.
#[derive(Clone, Copy, Debug)]
pub struct KeychainItem {
    service: &'static str,
    account: &'static str,
}

/// The hosted account's bearer credential.
const ACCOUNT_TOKENS: KeychainItem = KeychainItem {
    service: "com.kitling.desktop.account",
    account: "hosted-bearer-token",
};

/// The GitHub App user token Kitling uses to find plugins in the person's organizations.
pub(crate) const GITHUB_TOKENS: KeychainItem = KeychainItem {
    service: "com.kitling.desktop.github",
    account: "user-token",
};

#[derive(Clone, Copy, Debug, Default)]
pub struct PlatformCredentialStore;

impl CredentialStore for PlatformCredentialStore {
    fn load(&self) -> Result<Option<String>, CredentialStoreError> {
        ACCOUNT_TOKENS.load()
    }

    fn save(&self, token: &str) -> Result<(), CredentialStoreError> {
        ACCOUNT_TOKENS.save(token)
    }

    fn clear(&self) -> Result<(), CredentialStoreError> {
        ACCOUNT_TOKENS.clear()
    }
}

impl CredentialStore for KeychainItem {
    fn load(&self) -> Result<Option<String>, CredentialStoreError> {
        use security_framework::passwords::get_generic_password;
        use security_framework_sys::base::errSecItemNotFound;

        match get_generic_password(self.service, self.account) {
            Ok(bytes) => String::from_utf8(bytes)
                .map(Some)
                .map_err(|_| CredentialStoreError::Invalid),
            Err(error) if error.code() == errSecItemNotFound => Ok(None),
            Err(error) => Err(classify_keychain_error(error.code())),
        }
    }

    fn save(&self, token: &str) -> Result<(), CredentialStoreError> {
        security_framework::passwords::set_generic_password(
            self.service,
            self.account,
            token.as_bytes(),
        )
        .map_err(|error| classify_keychain_error(error.code()))
    }

    fn clear(&self) -> Result<(), CredentialStoreError> {
        use security_framework::passwords::delete_generic_password;
        use security_framework_sys::base::errSecItemNotFound;

        match delete_generic_password(self.service, self.account) {
            Ok(()) => Ok(()),
            Err(error) if error.code() == errSecItemNotFound => Ok(()),
            Err(error) => Err(classify_keychain_error(error.code())),
        }
    }
}

const fn classify_keychain_error(status: i32) -> CredentialStoreError {
    const ERR_SEC_USER_CANCELED: i32 = -128;
    const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25_308;
    const ERR_SEC_OPERATION_AUTH_DENIED: i32 = -25_337;

    match status {
        ERR_SEC_USER_CANCELED => CredentialStoreError::Canceled,
        security_framework_sys::base::errSecAuthFailed | ERR_SEC_OPERATION_AUTH_DENIED => {
            CredentialStoreError::AccessDenied
        }
        ERR_SEC_INTERACTION_NOT_ALLOWED => CredentialStoreError::Locked,
        _ => CredentialStoreError::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keychain_statuses_keep_actionable_failure_categories() {
        assert_eq!(
            classify_keychain_error(-128),
            CredentialStoreError::Canceled
        );
        assert_eq!(
            classify_keychain_error(security_framework_sys::base::errSecAuthFailed),
            CredentialStoreError::AccessDenied
        );
        assert_eq!(
            classify_keychain_error(-25_308),
            CredentialStoreError::Locked
        );
        assert_eq!(
            classify_keychain_error(-1),
            CredentialStoreError::Unavailable
        );
    }
}
