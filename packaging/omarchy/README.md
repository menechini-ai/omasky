# Omasky no Omarchy

O pacote (ou a instalação manual) só deposita os arquivos no lugar: **nada é
instalado nem ativado automaticamente** na sua conta. Plugin, overlay,
configuração e serviço são passos seus, com os comandos abaixo.

Arquivos que o pacote coloca no sistema:

- `/usr/bin/omasky` — binário
- `/usr/lib/systemd/user/omasky.service` — unidade de usuário (não habilitada)
- `/usr/share/omasky/omasky.status` — plugin da barra (estado)
- `/usr/share/omasky/omasky.settings` — plugin da barra (ajustes)
- `/usr/share/omasky/omasky.overlay` — overlay na tela
- `/usr/share/omasky/kokoro-tts` — adaptador de voz local Kokoro (copie para o venv, veja o README)
- `/usr/share/doc/omasky/*.example.toml` — modelos de configuração
- `/usr/share/doc/omasky/THIRD_PARTY.md` — avisos de código de terceiros
- `/usr/share/licenses/omasky/LICENSE` — licença MIT

## 1. Configuração (manual)

```sh
mkdir -p ~/.config/omasky ~/.local/share/omasky ~/.local/state
cp /usr/share/doc/omasky/config.example.toml ~/.config/omasky/config.toml
# opcionais: agents.example.toml, providers.example.toml, intents.example.toml, tasks.example.toml
```

O `omasky` procura os arquivos em `~/.config/omasky/`. Nada é copiado sozinho.

## 2. Plugin da barra (Quickshell)

```sh
omasky plugin install --from /usr/share/omasky/omasky.status   # pergunta antes; --yes não pergunta
omarchy plugin enable omasky.status
# painel de ajustes (chave só por stdin, aviso remoto antes de --yes):
omasky plugin install --id omasky.settings --from /usr/share/omasky/omasky.settings
omarchy plugin enable omasky.settings
```

O destino padrão é `~/.config/omarchy/plugins/<id>`. O `install`
**nunca sobrescreve** um plugin existente. Depois coloque o widget na barra
(veja `omarchy plugin`).

## 3. Overlay na tela

```sh
omasky overlay install --from /usr/share/omasky/omasky.overlay   # pergunta antes; --yes não pergunta
```

O destino padrão é `~/.local/share/omasky/overlay`, e o `install` também
**nunca sobrescreve** (para atualizar, apague a pasta de destino e repita).
Depois ative em `~/.config/omasky/config.toml`:

```toml
[overlay]
enabled = true
```

Com `enabled = true`, o próprio `omasky start` (e o serviço) liga o overlay.

## 4. Serviço systemd de usuário

```sh
systemctl --user daemon-reload          # se a unidade acabou de ser instalada
systemctl --user enable --now omasky.service
systemctl --user status omasky.service  # estado
systemctl --user disable --now omasky.service  # desligar
```

A unidade é de **usuário** (`systemd --user`), sobe junto com
`graphical-session.target` e executa `/usr/bin/omasky start` por padrão; se
você usa outro caminho (por exemplo `~/.cargo/bin/omasky` ou `~/.local/bin/omasky`),
edite essa linha. O pacote instala a unidade em `/usr/lib/systemd/user/`, mas não
a habilita nem a inicia. Para mudar sem editar o arquivo do sistema, use um
drop-in:

```sh
systemctl --user edit omasky.service
# [Service]
# ExecStart=
# ExecStart=%h/.local/bin/omasky start
```

Antes de habilitar, garanta que os caminhos de `ReadWritePaths=` existem:
`~/.config/omasky`, `~/.local/share/omasky`, `~/.local/state` e
`$XDG_RUNTIME_DIR/omasky` (este último fica em tmpfs e some ao sair da sessão;
recrie-o após cada login ou use um drop-in com `-` antes do caminho). Veja os
comentários da unidade em `packaging/systemd/omasky.service` e a seção
"Serviço systemd e pacote" no README.
