use crate::auth::jwt::{FamilyStore, rotate_refresh_token, verify_access_token};

pub fn handle_me(auth_header: &str, now: u64) -> Result<String, &'static str> {
    let claims = verify_access_token(auth_header, now)?;
    Ok(claims.sub)
}

pub fn handle_refresh(token: &str, family: &str, store: &mut FamilyStore) -> Result<String, &'static str> {
    let pair = rotate_refresh_token(token, family, store)?;
    Ok(pair.access_token)
}
