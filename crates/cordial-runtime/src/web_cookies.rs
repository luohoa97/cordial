//! Whose cookies the web windows hold. They share one jar while the client runs
//! (`cordial_window::webview`), and it must never pass from one account to the
//! next: a page would know both for the same visitor.

use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Owner {
    /// Nobody has signed in since the jar was empty.
    Nobody,
    Account(i64),
    /// More than one account, or one that could not be named.
    Unknown,
}

static OWNER: Mutex<Owner> = Mutex::new(Owner::Nobody);

impl Owner {
    /// Whose the jar is once `account` has signed in beside it. Signing in
    /// keeps the visitor, as a browser does.
    fn signed_in(self, account: i64) -> Owner {
        match self {
            Owner::Nobody => Owner::Account(account),
            Owner::Account(a) if a == account => self,
            _ => Owner::Unknown,
        }
    }

    /// Whether a window for `now` may use the jar.
    fn may_serve(self, now: Owner) -> bool {
        match now {
            Owner::Nobody => self == Owner::Nobody,
            Owner::Account(a) => self.signed_in(a) == now,
            Owner::Unknown => false,
        }
    }
}

/// An account signed in. Told here and not only at the next window, which may
/// open after it has signed out again.
pub fn signed_in(account: i64) {
    if let Ok(mut owner) = OWNER.lock() {
        *owner = owner.signed_in(account);
    }
}

/// A web window is opening, `with_login` when it is given the engine's login.
/// Returns whether the jar is not its to use, and takes it to be emptied if so.
pub fn belong_to_another(with_login: bool) -> bool {
    let now = match (with_login, crate::identity::current_user_id()) {
        (false, _) => Owner::Nobody,
        (true, Some(account)) => Owner::Account(account),
        (true, None) => Owner::Unknown,
    };
    let Ok(mut owner) = OWNER.lock() else { return true };
    !std::mem::replace(&mut *owner, now).may_serve(now)
}

#[cfg(test)]
mod tests {
    use super::Owner::{Account, Nobody, Unknown};

    #[test]
    fn a_jar_never_passes_from_one_account_to_another() {
        assert!(Nobody.may_serve(Nobody));
        assert!(Nobody.may_serve(Account(1)), "signing in keeps the visitor");
        assert!(Account(1).may_serve(Account(1)));
        assert!(!Account(1).may_serve(Account(2)), "another account");
        assert!(!Account(1).may_serve(Nobody), "signed out");
        // In and out again with no window in between.
        assert!(!Nobody.signed_in(1).may_serve(Nobody));
        assert!(!Nobody.signed_in(1).signed_in(2).may_serve(Account(2)));
        // A login without a name could be anybody's.
        assert!(!Unknown.may_serve(Unknown) && !Unknown.may_serve(Nobody) && !Nobody.may_serve(Unknown));
    }
}
