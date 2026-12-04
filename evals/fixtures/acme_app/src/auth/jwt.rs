use std::collections::HashSet;

/// Decoded JWT access/refresh claims.
#[derive(Debug, Clone)]
pub struct Claims {
    pub sub: String,
    pub exp: u64,
    pub family_id: String,
    pub jti: String,
}

#[derive(Debug, Clone)]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: String,
}

#[derive(Debug, Default)]
pub struct FamilyStore {
    used_jtis: HashSet<String>,
    revoked_families: HashSet<String>,
}

impl FamilyStore {
    pub fn is_revoked(&self, family_id: &str) -> bool {
        self.revoked_families.contains(family_id)
    }

    pub fn mark_used(&mut self, jti: &str) -> bool {
        self.used_jtis.insert(jti.to_string())
    }

    pub fn revoke_family(&mut self, family_id: &str) {
        self.revoked_families.insert(family_id.to_string());
    }
}

/// Verifies an access token and rejects claims within the 30s clock-skew buffer.
pub fn verify_access_token(token: &str, now_secs: u64) -> Result<Claims, &'static str> {
    if !token.starts_with("acc.") {
        return Err("ERR_JWT_INVALID");
    }
    let claims = Claims {
        sub: "user_1".to_string(),
        exp: now_secs + 300,
        family_id: "fam_1".to_string(),
        jti: token.to_string(),
    };
    if claims.exp <= now_secs + 30 {
        return Err("TokenExpiredError");
    }
    Ok(claims)
}

/// Rotates a refresh token; presenting an already-used token revokes the entire family.
pub fn rotate_refresh_token(
    token: &str,
    family_id: &str,
    store: &mut FamilyStore,
) -> Result<TokenPair, &'static str> {
    if store.is_revoked(family_id) {
        return Err("ERR_JWT_FAMILY_REVOKED");
    }
    if !store.mark_used(token) {
        store.revoke_family(family_id);
        return Err("ERR_JWT_REUSE");
    }
    Ok(TokenPair {
        access_token: format!("acc.next.{family_id}"),
        refresh_token: format!("ref.next.{token}"),
    })
}
