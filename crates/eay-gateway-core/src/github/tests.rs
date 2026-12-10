use super::{is_valid_repo_slug, parse_github_remote};

#[test]
fn parses_https_and_ssh_github_remotes() {
    assert_eq!(parse_github_remote("https://github.com/Eay-Core/eay-core.git"), Some(("Eay-Core".into(), "eay-core".into())));
    assert_eq!(parse_github_remote("git@github.com:nannndev/eay-workspace.git"), Some(("nannndev".into(), "eay-workspace".into())));
    assert_eq!(parse_github_remote("ssh://git@github.com/Eay-Core/site"), Some(("Eay-Core".into(), "site".into())));
    assert_eq!(parse_github_remote("https://gitlab.com/org/repo.git"), None);
}

#[test]
fn validates_repo_slugs_strictly() {
    assert!(is_valid_repo_slug("Eay-Core/eay-core"));
    assert!(is_valid_repo_slug("nannndev/eay-workspace"));
    assert!(!is_valid_repo_slug("../evil/repo"));
    assert!(!is_valid_repo_slug("owner/repo/extra"));
    assert!(!is_valid_repo_slug("owner/.hidden"));
}
