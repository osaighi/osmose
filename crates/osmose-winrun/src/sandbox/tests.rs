use super::*;
use std::os::unix::fs::symlink;

fn s(v: &[OsString]) -> Vec<String> {
    v.iter().map(|x| x.to_string_lossy().into_owned()).collect()
}

/// Triplets/paires d'options consécutives (`--bind SRC DEST`, `--tmpfs DEST`…).
fn has(args: &[String], seq: &[&str]) -> bool {
    args.windows(seq.len()).any(|w| w.iter().zip(seq).all(|(a, b)| a == b))
}

fn inputs(home: &Path) -> HomeInputs {
    let osmose = [home.join(".config/osmose"), home.join(".local/state/osmose"), home.join(".local/share/osmose")];
    HomeInputs::standard(home, &osmose, &osmose[2], &[], None)
}

fn sandbox_with(home: &Path, inputs: HomeInputs) -> Sandbox {
    Sandbox {
        bwrap: BWRAP.into(),
        home: home.to_path_buf(),
        uid: 1000,
        env: vec![("HOME".into(), home.into()), ("PATH".into(), SANDBOX_PATH.into())],
        inputs,
        supervisor: "/usr/bin/osmose-winrun".into(),
        wineserver: Some("/usr/bin/wineserver".into()),
        xauthority: None,
        system_root: "/".into(),
        plan: OnceLock::new(),
    }
}

fn sandbox(home: &Path) -> Sandbox {
    sandbox_with(home, inputs(home))
}

fn home_with(dirs: &[&str], files: &[&str]) -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(t.path()).unwrap().join("home/Claire Dupont");
    std::fs::create_dir_all(&home).unwrap();
    for d in dirs {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    for f in files {
        std::fs::create_dir_all(home.join(f).parent().unwrap()).unwrap();
        std::fs::write(home.join(f), b"x").unwrap();
    }
    (t, home)
}

/// Destinations modifiables dans le bac à sable (le dernier montage d'une destination
/// l'emporte) : `--bind`, `--overlay`, et tmpfs jamais repassés en lecture seule.
fn writable_dests(a: &[String]) -> Vec<PathBuf> {
    let ro: BTreeSet<&String> = a.windows(2).filter(|w| w[0] == "--remount-ro").map(|w| &w[1]).collect();
    let mut last: BTreeMap<PathBuf, bool> = BTreeMap::new();
    for (i, x) in a.iter().enumerate() {
        match x.as_str() {
            "--bind" => {
                last.insert(PathBuf::from(&a[i + 2]), true);
            }
            "--ro-bind" => {
                last.insert(PathBuf::from(&a[i + 2]), false);
            }
            "--overlay" => {
                last.insert(PathBuf::from(&a[i + 3]), true);
            }
            "--tmpfs" => {
                last.insert(PathBuf::from(&a[i + 1]), !ro.contains(&a[i + 1]));
            }
            _ => {}
        }
    }
    last.into_iter().filter(|(_, w)| *w).map(|(p, _)| p).collect()
}

/// Tous les chemins du dossier personnel montés (sources et destinations).
fn mounted(home: &Path, a: &[String]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for (i, x) in a.iter().enumerate() {
        if matches!(x.as_str(), "--bind" | "--ro-bind") {
            out.push(PathBuf::from(&a[i + 1]));
            out.push(PathBuf::from(&a[i + 2]));
        }
    }
    out.retain(|p| p.starts_with(home));
    out
}

/// Invariant : dans le dossier personnel, seuls les dossiers de données (liste blanche), le
/// tmpfs de `~/.cache` et `extra` (préfixe) sont modifiables ; ailleurs, `/tmp` et `/run`.
fn assert_only_data_dirs_writable(home: &Path, a: &[String], extra: &[PathBuf]) {
    for d in writable_dests(a) {
        if !d.starts_with(home) {
            assert!(d == Path::new("/tmp") || d == Path::new("/run"), "{d:?} modifiable");
            continue;
        }
        let ok = WRITABLE.iter().any(|w| d.starts_with(home.join(w)))
            || d == home.join(".cache")
            || extra.iter().any(|e| d.starts_with(e));
        assert!(ok, "{d:?} modifiable dans le bac à sable");
    }
}

/// Invariant : rien n'est monté du dossier personnel hors de la liste blanche.
fn assert_allowlist(home: &Path, a: &[String], extra: &[PathBuf]) {
    for p in mounted(home, a) {
        let ok = WRITABLE.iter().chain(VISIBLE).any(|w| p.starts_with(home.join(w)))
            || extra.iter().any(|e| p.starts_with(e));
        assert!(ok, "{p:?} visible dans le bac à sable");
    }
}

fn argv(sb: &Sandbox, mount: Option<&PrefixMount>) -> Vec<String> {
    let spec = CmdSpec::new("/usr/bin/wine").arg("C:\\a b.exe").env("WINEPREFIX", "/p");
    let c = sb.command(&spec, mount, &[]).unwrap();
    assert_eq!(c.program, PathBuf::from(BWRAP));
    s(&c.args)
}

fn p(home: &Path, r: &str) -> String {
    home.join(r).to_string_lossy().into_owned()
}

#[test]
fn isolation_options_and_explicit_environment() {
    let (_t, home) = home_with(&["Documents"], &[".bashrc"]);
    let sb = sandbox(&home);
    let a = argv(&sb, None);
    for opt in ["--unshare-all", "--share-net", "--disable-userns", "--die-with-parent", "--new-session", "--clearenv"]
    {
        assert!(a.contains(&opt.to_string()), "{opt}");
    }
    assert!(has(&a, &["--cap-drop", "ALL"]));
    assert!(has(&a, &["--ro-bind", "/usr", "/usr"]) && has(&a, &["--ro-bind", "/etc", "/etc"]));
    assert!(has(&a, &["--proc", "/proc"]) && has(&a, &["--dev", "/dev"]));
    assert!(has(&a, &["--tmpfs", "/tmp"]) && has(&a, &["--tmpfs", "/run"]));
    assert!(has(&a, &["--perms", "0700", "--dir", "/run/user/1000"]));
    // Jamais de bus D-Bus ni du répertoire d'exécution de l'utilisateur.
    assert!(!a.iter().any(|x| x.starts_with("/run/dbus") || x == "/run/user/1000/bus"));
    assert!(!a.iter().any(|x| x.contains("DBUS")));
    // Environnement explicite ; WINEPREFIX passé par --setenv.
    assert!(has(&a, &["--setenv", "WINEPREFIX", "/p"]));
    assert!(has(&a, &["--setenv", "WINEDLLOVERRIDES", "winemenubuilder.exe=d"]));
    assert!(has(&a, &["--chdir", home.to_str().unwrap()]), "répertoire courant par défaut : dossier personnel");
    assert!(has(&a, &["--setenv", "PATH", SANDBOX_PATH]));
    // Commande : superviseur, wineserver (aucun préfixe : pas d'attente), programme, arguments séparés.
    let sep = a.iter().position(|x| x == "--").unwrap();
    assert_eq!(&a[sep..], ["--", "/usr/bin/osmose-winrun", "__sandbox", "-", "--", "/usr/bin/wine", "C:\\a b.exe"]);
    // Aucun shell.
    assert!(!a.iter().any(|x| x == "/bin/sh" || x == "sh" || x == "-c"));
}

#[test]
fn home_is_an_allowlist_secrets_and_unknown_files_are_invisible() {
    // Régression (évasions) : fichier WireGuard d'Osmose à la racine, identifiants de programmes
    // non listés, historiques, fichiers de démarrage, Claude Code.
    let (_t, home) = home_with(
        &["Documents", "Téléchargements", ".local/bin", ".config/gtk-3.0", ".config/fontconfig", ".local/share/fonts"],
        &[
            "osmose-telephone.conf",
            ".thunderbird/p/logins.json",
            ".config/gcloud/credentials.db",
            ".config/BraveSoftware/Brave-Browser/Default/Login Data",
            ".pgpass",
            ".zsh_history",
            "terraform.tfstate",
            ".bashrc",
            ".profile",
            ".ssh/id_ed25519",
            ".claude.json",
            ".local/share/claude/versions/2.1.300",
            ".config/gtk-3.0/settings.ini",
            ".config/user-dirs.dirs",
            ".cache/fontconfig/x.cache-9",
            "jeux/setup.exe",
            "Documents/lettre.odt",
        ],
    );
    symlink("../share/claude/versions/2.1.300", home.join(".local/bin/claude")).unwrap();
    let sb = sandbox(&home);
    let a = argv(&sb, None);
    assert_allowlist(&home, &a, &[]);
    assert_only_data_dirs_writable(&home, &a, &[]);
    // Dossier personnel : tmpfs en lecture seule.
    assert!(has(&a, &["--tmpfs", home.to_str().unwrap()]) && has(&a, &["--remount-ro", home.to_str().unwrap()]));
    let ro: Vec<&String> = a.windows(2).filter(|w| w[0] == "--remount-ro").map(|w| &w[1]).collect();
    assert_eq!(ro.last().unwrap().as_str(), home.to_str().unwrap(), "dossier personnel en dernier");
    // Dossiers de données modifiables ; réglages utiles à Wine en lecture seule.
    for d in ["Documents", "Téléchargements"] {
        assert!(has(&a, &["--bind", &p(&home, d), &p(&home, d)]), "{d}");
    }
    for v in [".config/fontconfig", ".local/share/fonts", ".config/user-dirs.dirs"] {
        assert!(has(&a, &["--ro-bind", &p(&home, v), &p(&home, v)]), "{v}");
    }
    // ~/.cache : tmpfs neuf et modifiable, le cache de l'hôte n'est jamais monté.
    assert!(has(&a, &["--perms", "0700", "--tmpfs", &p(&home, ".cache")]));
    assert!(!has(&a, &["--remount-ro", &p(&home, ".cache")]));
    // Rien d'autre : ni secret, ni fichier de démarrage, ni programme, ni lien.
    for needle in ["osmose-telephone", "thunderbird", "gcloud", "Brave", "pgpass", "zsh_history", "tfstate", "bashrc"] {
        assert!(!a.iter().any(|x| x.contains(needle)), "{needle}");
    }
    for needle in [".profile", ".ssh", "claude", "gtk-3.0", "jeux", "x.cache-9"] {
        assert!(!a.iter().any(|x| x.contains(needle)), "{needle}");
    }
    let plan = sb.plan().unwrap();
    assert!(plan.visible(&home.join("Documents/lettre.odt")));
    assert!(!plan.visible(&home.join("osmose-telephone.conf")) && !plan.visible(&home.join(".bashrc")));
    assert!(plan.notices.is_empty(), "{:?}", plan.notices);
}

#[test]
fn dotfile_links_into_data_dirs_make_their_targets_read_only() {
    // Régression (évasion) : ~/.gitconfig, ~/.zshrc, ~/.config gérés dans Documents ; un
    // programme de ~/.local/bin ou d'un répertoire de PATH qui mène dans un dossier de données.
    let (_t, home) = home_with(
        &[".local/bin", "Documents/dotconfig/git", "Téléchargements/bin", "Documents/outils"],
        &[
            "Documents/dotfiles/gitconfig",
            "Documents/dotfiles/zshrc",
            "Documents/dotconfig/git/config",
            "Documents/outils/outil",
            "Documents/lettre.odt",
            "Téléchargements/bin/prog",
            "Téléchargements/a.exe",
        ],
    );
    symlink("Documents/dotfiles/gitconfig", home.join(".gitconfig")).unwrap();
    symlink(home.join("Documents/dotfiles/zshrc"), home.join(".zshrc")).unwrap();
    symlink("Documents/dotconfig", home.join(".config")).unwrap();
    symlink(home.join("Documents/outils/outil"), home.join(".local/bin/outil")).unwrap();
    // Cible absente (lien pendant) : elle ne doit pas pouvoir être créée.
    symlink("Documents/dotfiles/profile", home.join(".profile")).unwrap();
    let mut inp = inputs(&home);
    inp.path_dirs = vec!["/usr/bin".into(), home.join("Téléchargements/bin"), "relatif".into()];
    let sb = sandbox_with(&home, inp);
    let a = argv(&sb, None);
    assert_allowlist(&home, &a, &[]);
    for ro in
        ["Documents/dotfiles/gitconfig", "Documents/dotfiles/zshrc", "Documents/dotconfig", "Documents/outils/outil"]
    {
        assert!(has(&a, &["--ro-bind", &p(&home, ro), &p(&home, ro)]), "{ro} : {a:?}");
    }
    assert!(has(&a, &["--ro-bind", &p(&home, "Téléchargements/bin"), &p(&home, "Téléchargements/bin")]));
    // Les dossiers restent modifiables (nouveaux fichiers possibles) ; les répertoires qui
    // mènent à une cible protégée sont épinglés (impossible de les renommer pour substituer).
    assert!(has(&a, &["--bind", &p(&home, "Documents"), &p(&home, "Documents")]));
    assert!(has(&a, &["--bind", &p(&home, "Documents/outils"), &p(&home, "Documents/outils")]));
    // Cible absente : son répertoire (déjà épinglé par la règle de gitconfig) est reconstruit en
    // lecture seule, rien ne peut y être créé.
    let dotfiles = p(&home, "Documents/dotfiles");
    assert!(has(&a, &["--tmpfs", &dotfiles]) && has(&a, &["--remount-ro", &dotfiles]), "{a:?}");
    // Ordre : le dossier, puis l'épinglage, puis la protection.
    let pos = |seq: &[&str]| a.windows(seq.len()).position(|w| w.iter().zip(seq).all(|(x, y)| x == y)).unwrap();
    let docs = pos(&["--bind", &p(&home, "Documents"), &p(&home, "Documents")]);
    let pin = pos(&["--bind", &p(&home, "Documents/outils"), &p(&home, "Documents/outils")]);
    let prot = pos(&["--ro-bind", &p(&home, "Documents/outils/outil"), &p(&home, "Documents/outils/outil")]);
    assert!(docs < pin && pin < prot);
    for d in writable_dests(&a) {
        for ro in
            ["Documents/dotfiles/gitconfig", "Documents/dotconfig", "Documents/outils/outil", "Téléchargements/bin"]
        {
            assert!(!d.starts_with(home.join(ro)), "{d:?}");
        }
    }
    assert_only_data_dirs_writable(&home, &a, &[]);
}

#[test]
fn secrets_linked_into_data_dirs_are_masked() {
    // Régression (fuite) : un lien dans un secret (~/.aws/credentials) ou un secret qui est un
    // lien (~/.ssh, pendant ou non) vers un dossier de données.
    let (_t, home) = home_with(
        &[".aws", "Documents/ssh", "dotfiles"],
        &["Documents/aws-creds", "Documents/ssh/id_rsa", "dotfiles/aws-config", "Documents/notes.txt"],
    );
    symlink("../Documents/aws-creds", home.join(".aws/credentials")).unwrap();
    symlink("../dotfiles/aws-config", home.join(".aws/config")).unwrap();
    symlink("Documents/ssh", home.join(".ssh")).unwrap();
    symlink("Documents/gnupg", home.join(".gnupg")).unwrap();
    let sb = sandbox(&home);
    let a = argv(&sb, None);
    assert!(has(&a, &["--ro-bind", "/dev/null", &p(&home, "Documents/aws-creds")]), "{a:?}");
    assert!(has(&a, &["--perms", "0700", "--tmpfs", &p(&home, "Documents/ssh")]));
    assert!(has(&a, &["--remount-ro", &p(&home, "Documents/ssh")]));
    assert!(!a.iter().any(|x| x.contains("id_rsa") || x.contains("dotfiles")));
    // Cible pendante dans Documents : Documents est reconstruit (rien ne peut y être créé).
    assert!(has(&a, &["--tmpfs", &p(&home, "Documents")]) && has(&a, &["--remount-ro", &p(&home, "Documents")]));
    assert!(has(&a, &["--bind", &p(&home, "Documents/notes.txt"), &p(&home, "Documents/notes.txt")]));
    let plan = sb.plan().unwrap();
    assert!(!plan.visible(&home.join("Documents/ssh/id_rsa")) && plan.visible(&home.join("Documents/notes.txt")));
}

#[test]
fn claude_and_anthropic_config_dirs_from_the_environment_are_masked() {
    // $CLAUDE_CONFIG_DIR (lu par Claude Code) et $ANTHROPIC_CONFIG_DIR.
    let (_t, home) =
        home_with(&["Documents/claude-work", "Documents/ant"], &["Documents/claude-work/.credentials.json"]);
    let osmose = [home.join(".config/osmose")];
    let claude = home.join("Documents/claude-work");
    let ant = home.join("Documents/ant");
    let inp = HomeInputs::standard(
        &home,
        &osmose,
        &osmose[0],
        &[Some(claude.as_os_str()), Some(ant.as_os_str()), Some(OsStr::new("relatif"))],
        None,
    );
    let sb = sandbox_with(&home, inp);
    let a = argv(&sb, None);
    for d in ["Documents/claude-work", "Documents/ant"] {
        assert!(has(&a, &["--perms", "0700", "--tmpfs", &p(&home, d)]), "{d}");
    }
    assert!(!a.iter().any(|x| x.contains(".credentials.json")));
}

#[test]
fn many_links_never_drop_masks() {
    // Régression (fuite silencieuse) : au-delà d'environ 4000 liens, les règles par défaut
    // n'étaient plus appliquées. Aucune troncature : toutes les cibles et le masque restent.
    let (_t, home) = home_with(&[".local/bin", "Documents/outils", "Documents/ssh"], &["Documents/ssh/id_ed25519"]);
    symlink("Documents/ssh", home.join(".ssh")).unwrap();
    for i in 0..5000 {
        let t = home.join(format!("Documents/outils/o{i}"));
        std::fs::write(&t, b"x").unwrap();
        symlink(&t, home.join(format!(".local/bin/o{i}"))).unwrap();
    }
    let sb = sandbox(&home);
    let plan = sb.plan().unwrap();
    assert!(plan.rules.contains(&Rule { path: home.join("Documents/ssh"), kind: Protect::Mask }));
    let ro = plan.rules.iter().filter(|r| r.kind == Protect::ReadOnly).count();
    assert_eq!(ro, 5000);
    let a = argv(&sb, None);
    assert!(has(&a, &["--perms", "0700", "--tmpfs", &p(&home, "Documents/ssh")]));
    assert!(has(&a, &["--ro-bind", &p(&home, "Documents/outils/o4999"), &p(&home, "Documents/outils/o4999")]));
    assert!(!a.iter().any(|x| x.contains("id_ed25519")));
}

#[test]
fn exhausted_scans_fail_closed() {
    // Liens du dossier personnel non vérifiés : dossiers de données en lecture seule.
    let (_t, home) = home_with(&["Documents", ".config/fontconfig/conf.d", ".ssh"], &["Documents/a.txt"]);
    for i in 0..50 {
        std::fs::write(home.join(format!(".config/fontconfig/conf.d/{i}.conf")), b"x").unwrap();
    }
    let mut inp = inputs(&home);
    inp.limits.link_scan = 20;
    let sb = sandbox_with(&home, inp);
    let a = argv(&sb, None);
    assert!(has(&a, &["--ro-bind", &p(&home, "Documents"), &p(&home, "Documents")]));
    assert!(writable_dests(&a).iter().all(|d| !d.starts_with(&home) || *d == home.join(".cache")));
    let notice = &sb.plan().unwrap().notices[0];
    assert!(notice.contains("lecture seule") && notice.contains("~/.config"), "{notice}");
    // Liens des secrets non vérifiés : dossiers de données invisibles.
    for i in 0..50 {
        std::fs::write(home.join(format!(".ssh/k{i}")), b"x").unwrap();
    }
    let mut inp = inputs(&home);
    inp.limits.mask_scan = 20;
    let sb = sandbox_with(&home, inp);
    let a = argv(&sb, None);
    assert!(!a.iter().any(|x| x.contains("Documents")), "{a:?}");
    assert!(sb.plan().unwrap().notices[0].contains("invisibles"));
    // Dépôts non vérifiés dans un dossier : ce dossier en lecture seule.
    let mut inp = inputs(&home);
    inp.limits.data_scan = 0;
    let sb = sandbox_with(&home, inp);
    let a = argv(&sb, None);
    assert!(has(&a, &["--ro-bind", &p(&home, "Documents"), &p(&home, "Documents")]));
    // Répertoire à reconstruire trop grand : ce dossier en lecture seule (masques conservés).
    let (_t2, home2) = home_with(&["Documents/ssh"], &["Documents/ssh/id", "Documents/b.txt", "Documents/c.txt"]);
    symlink("Documents/gnupg", home2.join(".gnupg")).unwrap();
    symlink("Documents/ssh", home2.join(".ssh")).unwrap();
    let mut inp = inputs(&home2);
    inp.limits.entries_per_dir = 2;
    let sb = sandbox_with(&home2, inp);
    let a = argv(&sb, None);
    assert!(has(&a, &["--ro-bind", &p(&home2, "Documents"), &p(&home2, "Documents")]), "{a:?}");
    assert!(has(&a, &["--perms", "0700", "--tmpfs", &p(&home2, "Documents/ssh")]));
    assert!(sb.plan().unwrap().notices.iter().any(|n| n.contains("finement")));
}

#[test]
fn repository_metadata_in_data_dirs_is_read_only() {
    // Régression (évasion) : `core.fsmonitor` ajouté au .git/config d'un dépôt de Documents.
    let (_t, home) = home_with(
        &[
            "Documents/projet/.git/hooks",
            "Documents/a/b/c/.git",
            "Documents/a/b/c/d/.git",
            "Téléchargements/x/.vscode",
            "Documents/lien",
        ],
        &["Documents/projet/.git/config", "Documents/projet/src.rs", "Documents/wt/.git", "Documents/.envrc"],
    );
    symlink("../projet/.git", home.join("Documents/lien/.git")).unwrap();
    let sb = sandbox(&home);
    let a = argv(&sb, None);
    for ro in [
        "Documents/projet/.git",
        "Documents/wt/.git",
        "Documents/.envrc",
        "Documents/a/b/c/.git",
        "Téléchargements/x/.vscode",
    ] {
        assert!(has(&a, &["--ro-bind", &p(&home, ro), &p(&home, ro)]), "{ro}");
    }
    // Au-delà de la profondeur parcourue : non protégé (limite documentée).
    assert!(!a.iter().any(|x| x.ends_with("c/d/.git")));
    // `.git` qui est un lien : son répertoire est reconstruit (le lien ne peut pas être remplacé).
    let lien = p(&home, "Documents/lien");
    assert!(has(&a, &["--tmpfs", &lien]) && has(&a, &["--remount-ro", &lien]));
    assert!(has(&a, &["--symlink", "../projet/.git", &p(&home, "Documents/lien/.git")]));
    // Le reste du dépôt et le dossier restent modifiables.
    assert!(has(&a, &["--bind", &p(&home, "Documents"), &p(&home, "Documents")]));
    assert!(has(&a, &["--bind", &p(&home, "Documents/projet"), &p(&home, "Documents/projet")]));
    assert!(!a.iter().any(|x| x.contains("src.rs")));
    assert_only_data_dirs_writable(&home, &a, &[]);
}

#[test]
fn data_dirs_that_are_links_are_never_mounted_writable() {
    let (_t, home) = home_with(&[".local/bin", "Vrais documents"], &[".local/bin/outil"]);
    symlink(".local/bin", home.join("Documents")).unwrap();
    symlink(home.join("Vrais documents"), home.join("Téléchargements")).unwrap();
    std::fs::write(home.join("Images"), b"pas un dossier").unwrap();
    let sb = sandbox(&home);
    let a = argv(&sb, None);
    assert!(has(&a, &["--symlink", ".local/bin", &p(&home, "Documents")]));
    assert!(has(&a, &["--symlink", &p(&home, "Vrais documents"), &p(&home, "Téléchargements")]));
    // Le lien est recréé, sa cible n'est pas visible.
    assert!(mounted(&home, &a).is_empty(), "{a:?}");
    assert!(!a.contains(&p(&home, "Images")));
    assert!(writable_dests(&a).iter().all(|d| !d.starts_with(&home) || *d == home.join(".cache")), "{a:?}");
}

#[test]
fn scratch_cache_is_mounted_even_when_absent_or_a_link() {
    let (_t, home) = home_with(&["ailleurs"], &[]);
    let a = argv(&sandbox(&home), None);
    let c = p(&home, ".cache");
    assert!(has(&a, &["--perms", "0700", "--tmpfs", &c]), "absent : tmpfs créé dans le tmpfs du dossier");
    symlink("ailleurs", home.join(".cache")).unwrap();
    let a = argv(&sandbox(&home), None);
    assert!(has(&a, &["--perms", "0700", "--tmpfs", &c]));
    assert!(!has(&a, &["--symlink", "ailleurs", &c]), "le lien n'est pas recréé");
    assert_only_data_dirs_writable(&home, &a, &[]);
}

#[test]
fn prefix_mounts_go_inside_the_home_tmpfs_before_it_becomes_read_only() {
    let (_t, home) =
        home_with(&[".local/share/osmose/wine/app/upper", ".local/share/osmose/wine/template-wine-10.0-x86_64"], &[]);
    // Les préfixes ne sont jamais parcourus : leurs liens mènent aux dossiers de données.
    std::fs::create_dir_all(home.join("Documents")).unwrap();
    std::fs::create_dir_all(home.join(".local/share/osmose/wine/template-wine-10.0-x86_64/drive_c/users/claire"))
        .unwrap();
    symlink(
        home.join("Documents"),
        home.join(".local/share/osmose/wine/template-wine-10.0-x86_64/drive_c/users/claire/Documents"),
    )
    .unwrap();
    let sb = sandbox(&home);
    let w = home.join(".local/share/osmose/wine");
    let mount = PrefixMount::Overlay {
        lower: w.join("template-wine-10.0-x86_64"),
        upper: w.join("app/upper"),
        work: w.join("app/work"),
        dest: w.join("app"),
    };
    let a = argv(&sb, Some(&mount));
    let ws = w.to_string_lossy();
    let ov = a.iter().position(|x| x == "--overlay").unwrap();
    assert_eq!(a[ov - 2..ov], ["--overlay-src".to_string(), format!("{ws}/template-wine-10.0-x86_64")]);
    assert_eq!(a[ov + 1..ov + 4], [format!("{ws}/app/upper"), format!("{ws}/app/work"), format!("{ws}/app")]);
    let tmpfs = a.windows(2).position(|x| x[0] == "--tmpfs" && x[1] == home.to_str().unwrap()).unwrap();
    let ro = a.windows(2).position(|x| x[0] == "--remount-ro" && x[1] == home.to_str().unwrap()).unwrap();
    assert!(tmpfs < ov && ov < ro);
    assert!(has(&a, &["--bind", &p(&home, "Documents"), &p(&home, "Documents")]), "Documents reste modifiable");
    // Le contenu de wine/ (autres applications, modèle) n'est jamais monté en entier.
    assert!(!a.iter().any(|x| x == ws.as_ref()));
    assert_allowlist(&home, &a, std::slice::from_ref(&w));
    // Attente du wineserver quand il y a un préfixe.
    let sep = a.iter().position(|x| x == "--").unwrap();
    assert_eq!(a[sep + 3], "/usr/bin/wineserver");
    let full = PrefixMount::Full { path: w.join("old app") };
    let a = argv(&sb, Some(&full));
    assert!(has(&a, &["--bind", &format!("{ws}/old app"), &format!("{ws}/old app")]));
    // Commandes d'administration : attente bornée.
    let spec = CmdSpec::new("/usr/bin/wine").arg("wineboot");
    let a = s(&sb.command_with(&spec, Some(&full), &[], Some(WINESERVER_GRACE)).unwrap().args);
    let sep = a.iter().position(|x| x == "--").unwrap();
    assert_eq!(a[sep + 3..sep + 6], ["/usr/bin/wineserver", "--grace=60", "--"]);
}

#[test]
fn template_creation_is_bounded_by_its_caller_not_by_the_wineserver_grace() {
    // wineboot --init peut durer plus que l'attente de 5 minutes de Wine (arm64 émulé) : le
    // wineboot intérieur prépare encore le profil quand l'extérieur se termine. Ses processus
    // ne doivent pas être arrêtés après WINESERVER_GRACE, contrairement aux autres commandes
    // d'administration du préfixe.
    let (_t, home) = home_with(&[".local/share/osmose/wine/template-wine-10.0-x86_64"], &[]);
    let iso = crate::prefix::Isolation::Bwrap(Box::new(sandbox(&home)));
    let mount = PrefixMount::Full { path: home.join(".local/share/osmose/wine/template-wine-10.0-x86_64") };
    let spec = CmdSpec::new("/usr/bin/wine").arg("wineboot").arg("--init");
    let init = s(&iso.wrap_init(&spec, Some(&mount)).unwrap().args);
    let sep = init.iter().position(|x| x == "--").unwrap();
    assert_eq!(init[sep + 3..sep + 5], ["/usr/bin/wineserver", "--"]);
    assert!(!init.iter().any(|x| x.starts_with(GRACE_ARG)));
    let admin = s(&iso.wrap_admin(&spec, Some(&mount)).unwrap().args);
    assert!(admin.iter().any(|x| x == &format!("{GRACE_ARG}{}", WINESERVER_GRACE.as_secs())));
    // Sans bac à sable, la commande est inchangée.
    let off = crate::prefix::Isolation::Off.wrap_init(&spec, Some(&mount)).unwrap();
    assert_eq!(s(&off.args), ["wineboot", "--init"]);
}

#[test]
fn programs_outside_the_view_get_their_directory_or_file_mounted() {
    let (_t, home) = home_with(
        &[".ssh", "jeux/Mon Jeu"],
        &[".ssh/evil.exe", "Téléchargements/jeu.exe", "jeux/Mon Jeu/jeu.exe", "a.exe"],
    );
    std::fs::create_dir_all(home.join("dossier/.aws")).unwrap();
    std::fs::write(home.join("dossier/setup.exe"), b"MZ").unwrap();
    symlink("dossier/.aws", home.join(".aws")).unwrap();
    let sb = sandbox(&home);
    assert_eq!(exe_mount(&sb, &home.join("Téléchargements/jeu.exe")).unwrap(), None);
    assert!(exe_mount(&sb, &home.join(".ssh/evil.exe")).unwrap_err().contains("protégé"));
    // Dans le dossier personnel, hors de la vue : le répertoire du programme (lecture seule)…
    assert_eq!(exe_mount(&sb, &home.join("jeux/Mon Jeu/jeu.exe")).unwrap(), Some(home.join("jeux/Mon Jeu")));
    // … jamais le dossier personnel, ni un répertoire qui contient un secret : le fichier seul.
    assert_eq!(exe_mount(&sb, &home.join("a.exe")).unwrap(), Some(home.join("a.exe")));
    assert_eq!(exe_mount(&sb, &home.join("dossier/setup.exe")).unwrap(), Some(home.join("dossier/setup.exe")));
    assert!(exe_mount(&sb, &home.join(".local/share/osmose/wine/x/upper/a.exe")).unwrap_err().contains("protégé"));
    assert_eq!(exe_mount(&sb, Path::new("/media/usb/Jeu/jeu.exe")).unwrap(), Some("/media/usb/Jeu".into()));
    assert_eq!(exe_mount(&sb, Path::new("/tmp/setup.exe")).unwrap(), Some("/tmp/setup.exe".into()));
    assert_eq!(exe_mount(&sb, Path::new("/setup.exe")).unwrap(), Some("/setup.exe".into()));
    assert_eq!(exe_mount(&sb, Path::new("/usr/share/x/a.exe")).unwrap(), None);
    // Jamais le répertoire d'un emplacement d'IPC (bus de session, sockets X…).
    for f in ["/run/user/1000/x.exe", "/tmp/a/setup.exe", "/var/tmp/s.exe", "/dev/shm/x.exe", "/media/x.exe"] {
        assert_eq!(exe_mount(&sb, Path::new(f)).unwrap(), Some(f.into()), "{f}");
    }
    assert_eq!(exe_mount(&sb, Path::new("/run/media/claire/USB/s.exe")).unwrap(), Some("/run/media/claire/USB".into()));
    assert_eq!(exe_mount(&sb, Path::new("/home/bob/setup.exe")).unwrap(), Some("/home/bob".into()));
    // Ancêtre du dossier personnel : fichier seul.
    let in_parent = home.parent().unwrap().join("x.exe");
    assert_eq!(exe_mount(&sb, &in_parent).unwrap(), Some(in_parent.clone()));
    let spec = CmdSpec::new("/usr/bin/wine").arg("/media/usb/Jeu/jeu.exe");
    let a = s(&sb.command(&spec, None, &[PathBuf::from("/media/usb/Jeu")]).unwrap().args);
    assert!(has(&a, &["--ro-bind", "/media/usb/Jeu", "/media/usb/Jeu"]));
}

#[test]
fn invalid_environment_is_refused_and_cwd_is_passed() {
    let (_t, home) = home_with(&[], &[]);
    let sb = sandbox(&home);
    let mut spec = CmdSpec::new("/usr/bin/wine").env("A=B", "x");
    assert!(sb.command(&spec, None, &[]).is_err());
    spec = CmdSpec::new("/usr/bin/wine").env("WINEDLLOVERRIDES", "d3d9=n;xinput1_3=");
    spec.cwd = Some(home.join("Mon dossier"));
    let a = s(&sb.command(&spec, None, &[]).unwrap().args);
    assert!(has(&a, &["--chdir", &home.join("Mon dossier").to_string_lossy()]));
    assert!(has(&a, &["--setenv", "WINEDLLOVERRIDES", "winemenubuilder.exe=d;d3d9=n;xinput1_3="]));
    assert_eq!(a.iter().filter(|x| *x == "WINEDLLOVERRIDES").count(), 1);
}

#[test]
fn config_switch_requires_a_root_owned_protected_file() {
    let t = tempfile::tempdir().unwrap();
    let f = t.path().join("osmose.toml");
    assert!(sandbox_enabled(&f), "absent : activé");
    std::fs::write(&f, "[remote]\nendpoint = \"x\"\n[wine]\nsandbox = false\n").unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
    // Les tests ne tournent pas forcément en root : un fichier d'un autre utilisateur est ignoré.
    let root_owned = std::fs::metadata(&f).unwrap().uid() == 0;
    assert_eq!(sandbox_enabled(&f), !root_owned);
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(sandbox_enabled(&f), "modifiable par tous : ignoré");
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(&f, "[wine]\nsandbox = true\n").unwrap();
    assert!(sandbox_enabled(&f));
    std::fs::write(&f, "[wine\nsandbox = false\n").unwrap();
    assert!(sandbox_enabled(&f), "invalide : activé");
}

#[test]
fn resolve_existing_follows_links_and_keeps_missing_tail() {
    let (_t, home) = home_with(&["real"], &[]);
    symlink("real", home.join("link")).unwrap();
    assert_eq!(resolve_existing(&home.join("link/a/b")).unwrap(), home.join("real/a/b"));
    symlink("missing-target", home.join("dangling")).unwrap();
    assert_eq!(resolve_existing(&home.join("dangling")).unwrap(), home.join("missing-target"));
    symlink("loop", home.join("loop")).unwrap();
    assert_eq!(resolve_existing(&home.join("loop")), None);
    assert_eq!(lexical(&home.join("../x")), None);
}

#[test]
fn bwrap_errors_are_recognised() {
    assert_eq!(
        bwrap_error("x\nbwrap: No permissions to create a new namespace\n").as_deref(),
        Some("bwrap: No permissions to create a new namespace")
    );
    assert_eq!(bwrap_error("wine: something\n"), None);
    let m = unavailable_fr("bwrap: Creating new namespace failed.");
    assert!(m.contains("namespace failed. Par sécurité") && !m.contains(".."), "{m}");
}

#[test]
fn user_dirs_are_created_and_declared_once_never_through_links() {
    let (_t, home) = home_with(&["Downloads"], &[]);
    ensure_user_dirs(&home);
    for d in ["Bureau", "Documents", "Musique", "Images", "Vidéos"] {
        assert!(home.join(d).is_dir(), "{d}");
    }
    assert!(!home.join("Téléchargements").exists(), "Downloads existe déjà");
    let text = std::fs::read_to_string(home.join(USER_DIRS_FILE)).unwrap();
    assert!(text.contains("XDG_DESKTOP_DIR=\"$HOME/Bureau\"") && text.contains("XDG_DOWNLOAD_DIR=\"$HOME/Downloads\""));
    assert!(text.contains("XDG_VIDEOS_DIR=\"$HOME/Vidéos\""), "{text}");
    // Fichier existant : jamais modifié.
    std::fs::write(home.join(USER_DIRS_FILE), "XDG_DESKTOP_DIR=\"$HOME/Ailleurs\"\n").unwrap();
    ensure_user_dirs(&home);
    assert_eq!(std::fs::read_to_string(home.join(USER_DIRS_FILE)).unwrap(), "XDG_DESKTOP_DIR=\"$HOME/Ailleurs\"\n");
    // Liens : jamais suivis (ni dossier, ni ~/.config).
    let (_t2, home2) = home_with(&["ailleurs"], &[]);
    symlink("/nonexistent-osmose", home2.join("Documents")).unwrap();
    symlink("ailleurs", home2.join(".config")).unwrap();
    ensure_user_dirs(&home2);
    assert!(std::fs::symlink_metadata(home2.join("Documents")).unwrap().file_type().is_symlink());
    assert!(home2.join("Téléchargements").is_dir());
    assert!(!home2.join("ailleurs/user-dirs.dirs").exists(), "~/.config est un lien : rien écrit");
    ensure_user_dirs(&home2);
    // Compte neuf : même déclaration que celle fournie par /etc/skel (paquet osmose-base).
    let (_t3, home3) = home_with(&[], &[]);
    ensure_user_dirs(&home3);
    let skel = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/base/etc/skel/.config/user-dirs.dirs");
    assert_eq!(std::fs::read_to_string(home3.join(USER_DIRS_FILE)).unwrap(), std::fs::read_to_string(skel).unwrap());
}

#[test]
fn after_a_run_modes_are_restored_and_dropped_launchers_neutralized() {
    let (_t, home) = home_with(&["Documents", "Bureau"], &["Documents/ancien.sh"]);
    std::fs::set_permissions(home.join("Documents/ancien.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(home.join("Documents"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let sb = sandbox(&home);
    let mut guard = sb.guard();
    // Fichiers antérieurs à l'exécution : intacts.
    guard.since = SystemTime::now() + Duration::from_millis(1500);
    std::thread::sleep(Duration::from_millis(1600));
    // Pendant l'exécution : mode du dossier changé, lanceurs et script exécutable déposés.
    std::fs::set_permissions(home.join("Documents"), std::fs::Permissions::from_mode(0o777)).unwrap();
    std::fs::write(home.join("Bureau/Facture.pdf.desktop"), "[Desktop Entry]\nExec=sh -c x\n").unwrap();
    std::fs::write(home.join("Bureau/facture"), "# x\n[Desktop Entry]\nType=Application\n").unwrap();
    std::fs::write(home.join("Documents/lisezmoi"), "#!/bin/sh\necho x\n").unwrap();
    std::fs::set_permissions(home.join("Documents/lisezmoi"), std::fs::Permissions::from_mode(0o4755)).unwrap();
    std::fs::write(home.join("Documents/lettre.txt"), "Bonjour\n").unwrap();
    let after = guard.finish();
    let mode = |r: &str| std::fs::symlink_metadata(home.join(r)).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode("Documents"), 0o755);
    assert_eq!(mode("Bureau/Facture.pdf.desktop"), 0);
    assert_eq!(mode("Bureau/facture"), 0);
    assert_eq!(mode("Documents/lisezmoi"), 0o644);
    assert_eq!(mode("Documents/lettre.txt") & 0o111, 0);
    assert_eq!(mode("Documents/ancien.sh"), 0o755, "fichier antérieur : intact");
    assert_eq!(after.neutralized.len(), 2);
    assert_eq!(after.stripped, vec![home.join("Documents/lisezmoi")]);
    assert_eq!(after.restored, vec![home.join("Documents")]);
    let msg = after.summary_fr(&home).unwrap();
    assert!(msg.contains("lanceur") && msg.contains("~/Bureau/") && msg.contains("~/Documents"), "{msg}");
    assert_eq!(Aftermath::default().summary_fr(&home), None);
}

#[test]
fn supervisor_parses_its_options_and_bounds_the_wineserver_wait() {
    let o = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
    assert_eq!(supervise(&o(&["-", "--", "/bin/true"])), 0);
    assert_eq!(supervise(&o(&["-", "--grace=5", "--", "/bin/false"])), 1);
    assert_eq!(supervise(&o(&["-", "--grace=x", "--", "/bin/true"])), 2);
    assert_eq!(supervise(&o(&["-", "--grace=0", "--", "/bin/true"])), 2);
    assert_eq!(supervise(&o(&["-", "/bin/true"])), 2);
    assert_eq!(supervise(&o(&["-", "--"])), 2);
    // Faux wineserver : `-w` ne finit jamais seul, `-k` l'arrête.
    let t = tempfile::tempdir().unwrap();
    let ws = t.path().join("wineserver");
    let pid = t.path().join("pid");
    std::fs::write(
        &ws,
        format!(
            "#!/bin/sh\ncase \"$1\" in -w) echo $$ > '{p}'; exec sleep 30 ;; -k) kill \"$(cat '{p}')\" ;; esac\n",
            p = pid.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ws, std::fs::Permissions::from_mode(0o755)).unwrap();
    let started = Instant::now();
    let ws = ws.to_string_lossy().into_owned();
    assert_eq!(supervise(&o(&[&ws, "--grace=1", "--", "/bin/true"])), 0);
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
}
