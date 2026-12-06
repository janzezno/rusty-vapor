//! Names for common `EResult` codes. Steam sends only the number.

/// `EResult::OK`.
pub const OK: i32 = 1;

/// The `EResult` name for `code`, if it is one this client knows.
pub fn name(code: i32) -> Option<&'static str> {
    Some(match code {
        1 => "OK",
        2 => "Fail",
        3 => "NoConnection",
        5 => "InvalidPassword",
        6 => "LoggedInElsewhere",
        8 => "InvalidParam",
        9 => "FileNotFound",
        10 => "Busy",
        15 => "AccessDenied",
        16 => "Timeout",
        20 => "ServiceUnavailable",
        25 => "LimitExceeded",
        27 => "Expired",
        29 => "DuplicateRequest",
        40 => "Blocked",
        41 => "Ignored",
        42 => "NoMatch",
        48 => "TryAnotherCM",
        63 => "AccountLogonDenied",
        65 => "InvalidLoginAuthCode",
        84 => "RateLimitExceeded",
        85 => "AccountLoginDeniedNeedTwoFactor",
        87 => "AccountLoginDeniedThrottle",
        88 => "TwoFactorCodeMismatch",
        _ => return None,
    })
}
