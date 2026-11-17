//! The `Quality` service (proto/radiance/flow/v1/quality.proto): what the Code quality tab and the pull request panel
//! read (staff may look: monitor scope) and the repo's gate settings (only the owner: admin scope). Reports of
//! findings carry fingerprints, never the text a scanner matched.
use radiance_flow_core::pb;
use radiance_flow_core::{Error, Result};

use crate::api::Api;
use crate::auth::Principal;

fn named(name: &str) -> Result<()> {
    if name.split_once('/').is_some_and(|(o, n)| !o.is_empty() && !n.is_empty() && !n.contains('/') && name.len() <= 201) {
        Ok(())
    } else {
        Err(Error::Invalid("full_name must be owner/name".into()))
    }
}

impl Api {
    pub async fn quality_get_repo(&self, p: &Principal, r: pb::QualityRepoRequest) -> Result<pb::QualityRepo> {
        p.require_monitor()?;
        named(&r.full_name)?;
        self.engine.quality_repo(&r.full_name).await
    }

    pub async fn quality_list_findings(&self, p: &Principal, r: pb::ListFindingsRequest) -> Result<pb::ListFindingsResponse> {
        p.require_monitor()?;
        named(&r.full_name)?;
        self.engine.quality_findings(r).await
    }

    pub async fn quality_list_coverage(&self, p: &Principal, r: pb::ListCoverageRequest) -> Result<pb::ListCoverageResponse> {
        p.require_monitor()?;
        named(&r.full_name)?;
        self.engine.quality_coverage(r).await
    }

    pub async fn quality_get_pull(&self, p: &Principal, r: pb::QualityPullRequest) -> Result<pb::QualityPull> {
        p.require_monitor()?;
        named(&r.full_name)?;
        if r.number <= 0 {
            return Err(Error::Invalid("pull request number".into()));
        }
        self.engine.quality_pull(r).await
    }

    pub async fn quality_put_settings(&self, p: &Principal, r: pb::QualitySettings) -> Result<pb::QualitySettings> {
        p.require_admin()?;
        named(&r.full_name)?;
        self.engine.quality_put_settings(r, &p.who()).await
    }
}
