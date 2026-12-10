use super::*;

#[test]
fn test_default_args() {
    let cli = Cli::try_parse_from(["mini-dock", "run", "--base", "ubuntu"]).unwrap();

    let Commands::Run(config) = cli.command;

    assert_eq!(config.base, PathBuf::from("ubuntu"));
    assert!(config.layers.is_empty());
    assert_eq!(config.hostname, "mini-container");
    assert_eq!(config.cmd, vec![CString::new("/bin/sh").unwrap()]);
}

#[test]
fn test_full_args() {
    let cli = Cli::try_parse_from([
        "mini-dock",
        "run",
        "-b",
        "ubuntu",
        "-l",
        "layer1",
        "-l",
        "layer2",
        "--hostname",
        "test",
        "--",
        "/bin/bash",
        "-i",
    ])
    .unwrap();

    let Commands::Run(config) = cli.command;

    assert_eq!(config.base, PathBuf::from("ubuntu"));
    assert_eq!(
        config.layers,
        vec![PathBuf::from("layer1"), PathBuf::from("layer2")]
    );
    assert_eq!(config.hostname, "test");
    assert_eq!(
        config.cmd,
        vec![
            CString::new("/bin/bash").unwrap(),
            CString::new("-i").unwrap(),
        ]
    );
}

#[test]
fn test_missing_base() {
    let result = Cli::try_parse_from(["mini-dock", "run"]);

    assert!(result.is_err());
}
