//! Apoio aos testes: scripts recém-criados podem dar `ETXTBSY` se outra thread fizer fork
//! enquanto o arquivo ainda está aberto para escrita.

/// Primeira linha após o shebang dos falsos que registram chamadas: a sonda de `wait_executable`
/// (que roda o script sem argumentos) sai sem deixar rastro.
pub const PROBE_GUARD: &str = r#"[ "$OMASKY_TEST_PROBE" = 1 ] && exit 0"#;

pub fn wait_executable(path: &std::path::Path) {
    for _ in 0..200 {
        match std::process::Command::new(path)
            .env("OMASKY_TEST_PROBE", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            Err(e) if e.raw_os_error() == Some(26) => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            Err(e) => panic!("script de teste não executa: {e}"),
        }
    }
    panic!("script de teste continua ocupado");
}

/// Cria `dir/name` como script `sh` executável (0755) com o `body` e espera ele ficar executável.
pub fn fake_bin(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{PROBE_GUARD}\n{body}\n"))
        .expect("grava o script de teste");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("torna o script executável");
    wait_executable(&path);
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_bin_nao_registra_a_sonda_de_wait_executable() {
        let dir = std::env::temp_dir().join(format!("omasky-testutil-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("log");
        let bin = fake_bin(&dir, "falso", &format!("echo \"$@\" >> {}", log.display()));
        assert_eq!(std::fs::read_to_string(&log).unwrap_or_default(), "");
        // A sonda real morre logo após o spawn (corrida); aqui ela roda até o fim, de forma determinística.
        let mut probe = std::process::Command::new(&bin);
        assert!(
            probe
                .env("OMASKY_TEST_PROBE", "1")
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(std::fs::read_to_string(&log).unwrap_or_default(), "");
        std::process::Command::new(&bin).arg("x").status().unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "x\n");
    }
}
