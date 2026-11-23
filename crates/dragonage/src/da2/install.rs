//! A summary of a Dragon Age II install, for `origins_engine --game da2 <dir>`: the resources that index,
//! the campaigns that discover, and how much of the script table the Origins implementations cover.

use std::path::Path;

use aurora::dao::index_da2_with_names;

use super::routines;
use super::GameVariant;
use crate::campaigns::Campaigns;

/// The install summary as text. Errors if `game_dir` is not a Dragon Age II install (an
/// Origins install is named as one in the error).
pub fn summary(game_dir: &Path) -> aurora::Result<String> {
    let (_rm, names) = index_da2_with_names(game_dir)?;
    let campaigns = Campaigns::discover_for(game_dir, GameVariant::Dragon2);

    let mut out = format!(
        "{}: {} named resources indexed\n",
        GameVariant::Dragon2.name(),
        names.len()
    );
    for campaign in &campaigns.playable {
        out.push_str(&format!(
            "campaign \"{}\": entry area \"{}\", {} area nodes\n",
            campaign.uid,
            campaign.entry_area,
            campaign.areas().len()
        ));
    }
    if !campaigns.failures.is_empty() {
        out.push_str(&format!(
            "{} campaign files could not be read\n",
            campaigns.failures.len()
        ));
    }
    out.push_str(&routines::coverage().summary());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::summary;

    #[test]
    fn a_missing_install_is_not_summarised() {
        let err = summary(Path::new("/nonexistent/dragon-age-ii")).unwrap_err();
        assert!(
            err.to_string().contains("not a Dragon Age II install"),
            "{err}"
        );
    }
}
