# Omasky

Assistente de voz nativo para Omarchy, em Rust. Sem Electron.

**Estado: Grupos A a D da missão de ação por voz e autonomia local (agir nos apps, ler melhor, painel de configurações, voz local Kokoro, medidor de uso, catálogo de providers e `Reload` do daemon), mais o agente `browser` (pesquisa, `open_url` e controle pela tela/teclado) e o agente `system` para comandos do Omarchy, sobre as fases anteriores.** Voz (Superwhisper), resposta falada (edge-tts ou Kokoro local), comandos locais, socket de controle, provedores de modelos, descoberta do Omarchy e agentes: o que não é um comando local vai ao orquestrador, que delega a agentes (`system`, `vision`, `browser`, `desktop`) com ferramentas de leitura e de ação controladas. Sem `agents.toml`, o daemon continua devolvendo eco ("Você disse: ..."). Veja o [ROADMAP](ROADMAP.md) e as [decisões](DECISIONS.md).

## Privacidade

- Com `edge-tts` (padrão), o texto das respostas faladas é enviado ao serviço **Microsoft Edge TTS**; com `mouth.provider = "kokoro"` a voz é local e o texto fica na máquina.
- Se o Superwhisper está em modo cloud, o **áudio** da sua voz sai da máquina. Confira com `superwhisper status` (`workers.asr.backend`).
- Nenhum áudio, transcrição ou captura é guardado pelo Omasky.
- Com agentes, o **texto falado** e o **conteúdo devolvido pelas ferramentas** (inclusive imagens da tela, na rota de imagem) vão ao provider do agente. Se o provider é remoto (OpenAI, Anthropic, OpenRouter), saem da máquina. Títulos de janela (`get_windows`, `get_workspaces`) são sensíveis: só vão a provider remoto com `allow_remote_sensitive = true` no agente. Use um provider local (Ollama) para evitar isso.
- `omasky doctor` lista os avisos de privacidade que valem para a configuração atual (os mesmos que o `start` registra). Sem `--online`, ele não abre conexão com provider nenhum; com a flag, envia só a mensagem `ping` aos providers ativos, e nunca ao `claude-cli`.

## Requisitos

- Omarchy com Hyprland, Superwhisper (`/usr/bin/superwhisper`), `ffplay` (ou `mpv`).
- Rust (`mise use -g rust`) para compilar.
- Opcionais para as ações da missão: `wtype` (digitar/atalhos), `ydotool` + `ydotoold` e `/dev/uinput` (clicar/preencher), `tmux`, `wl-paste` (seleção primária), `loginctl` (tela bloqueada). O `omasky doctor` confere todos e só avisa.
- edge-tts em ambiente isolado:

```sh
mkdir -p ~/.local/share/omasky && cd ~/.local/share/omasky
uv venv edge-venv && uv pip install --python edge-venv/bin/python edge-tts
```

## Colagem automática do Superwhisper

O Superwhisper cola a fala na janela ativa (`autoPasteEnabled`). O Omasky **recusa ouvir** nesse modo, para não digitar suas falas nos aplicativos. Desligue com:

```sh
superwhisper general set autoPasteEnabled false
```

O idioma do Superwhisper (`language`) também influencia o reconhecimento; use `pt` ou `auto` para português.

## Uso

```sh
cargo build --release
target/release/omasky start        # daemon em primeiro plano; se já há um, pede que ele encerre (`quit`) e assume o lugar
```

Em outro terminal:

```sh
omasky listen        # começa a gravar
omasky stop          # para e processa o que foi dito
omasky toggle        # alterna listen e stop
omasky cancel        # aborta gravação, fala ou execução
omasky status        # estado atual
omasky doctor        # confere o ambiente sem alterar nada (--online testa providers)
omasky say "Olá"     # fala o texto
omasky reload        # reconstrói o daemon em processo com os TOMLs atuais (só ocioso, fora de reunião/notas)
omasky settings get  # ajustes efetivos sem segredo (--json para JSON)
omasky send "abrir terminal"   # trata o texto como se tivesse sido ouvido
omasky events        # eventos em JSON, um por linha (inclui `provider` e `tool` dos agentes)
omasky quit          # encerra o daemon
omasky intents list
omasky intents test "por favor, abra o terminal"
```

Falar de novo (`listen`) durante uma resposta interrompe a fala (barge-in).

## Segurar para falar

Por padrão o atalho alterna: um toque começa a ouvir, outro para. Para falar só enquanto segura a tecla:

```sh
omasky shortcut set "SUPER + ALT + V" --hold
omasky shortcut show                              # no modo segurar, imprime "(segurar)"
omasky shortcut set "SUPER + ALT + V" --toggle    # volta ao toque
```

O `set` troca só a linha do Omasky no `bindings.lua`: faz backup (`.omasky-bak-AAAAMMDDHHMMSS`), pede confirmação `[s/N]` (`--yes` pula), escreve num temporário e troca por `rename` atômico. Sem `--hold`/`--toggle`, o modo atual é mantido e só as teclas mudam. Ele recusa executável fora do padrão `/caminho/omasky`, linha duplicada ou a falta do helper `o.bind_hold` do Omarchy. O Hyprland recarrega o arquivo sozinho; se não, rode `hyprctl reload`.

No modo segurar, apertar roda `omasky listen` e soltar roda `omasky release` (comando oculto no `--help`). O `release` envia `Stop`, tenta de novo por até 1,2 s (8 × 150 ms) quando o `listen` ainda está começando, sai 0 sem fazer nada se você não está ouvindo e falha com `erro:` se o daemon não existe. Limite: um `listen` atrasado mais de 1,2 s deixa a gravação ligada até você usar Esc duas vezes, `omasky cancel` ou o toggle.

## Esc duas vezes

Opt-in, para parar gravação, fala ou execução sem tirar o Esc dos aplicativos:

```sh
omasky shortcut esc on     # acrescenta o bloco gerenciado ao fim do bindings.lua
omasky shortcut esc show   # ligado ou desligado
omasky shortcut esc off    # remove só o bloco
```

O bind usa `non_consuming = true`: o primeiro Esc chega ao aplicativo na hora; se vier um segundo em até 500 ms, o Omasky roda `omasky cancel`. O bloco fica entre os marcadores `-- omasky:esc-stop begin/end`, tem backup e confirmação (`--yes` pula), é idempotente e não toca em nada fora dele. `esc on` recusa se já existir outro bind de Escape sem modificador (`SUPER + ESCAPE` não conta) ou marcadores quebrados; `esc off` remove só o trecho entre os marcadores.

Limites: o contador zera no reload do Hyprland, não vale na tela de bloqueio nem com aplicativo que inibe atalhos (VM, desktop remoto), e não cancela tarefas de fundo (use `omasky tasks cancel`). Mesmo ocioso, cada par de Esc gera um `omasky cancel` que sai 0 com "nada para cancelar".

## Doctor

```sh
omasky doctor            # somente leitura; não cria, altera nem apaga nada
omasky doctor --online   # também envia "ping" aos providers ativos
```

Mostra, em português e por seções (configuração, binários e versões, permissões, socket e daemon, Secret Service, providers, privacidade e atalho), o que está ok, o que é aviso e o que é crítico. Sai 0 sem nenhuma `[FALHA]`, 1 com alguma e 2 em argumento inválido.

- `[FALHA]`: config, providers ou agents inválidos; `superwhisper` ausente; `edge-tts` ausente quando o provider de voz é `edge-tts`, ou `kokoro-tts` ausente quando é `kokoro`; `bwrap`/`prlimit`/`qs` ausentes com a função ligada; pasta, arquivo ou socket do Omasky com acesso de grupo/outros, symlink ou dono diferente.
- `[aviso]`: config legível por outros (ex.: 644), binários opcionais ausentes (`grim`, `slurp`, `tesseract`, idioma `por`/`eng`, `hyprctl`, `wtype`, `ydotool`, `tmux`, `wl-paste`, `loginctl`, `secret-tool`), `ydotool` sem `/dev/uinput`/grupo `input`/socket do `ydotoold`, daemon fora do ar, overlay desligado, atalho ausente ou em conflito, e Esc consumido por outro bind.
- `[não verificado]`: o que o ambiente não permite conferir (sessão Hyprland, `busctl`, versão sem flag conhecida).

O doctor nunca imprime chave nem `base_url`; mostra o provider, se é local ou REMOTO, se está ativo e de onde vem a chave, além da voz (Kokoro local ou Edge TTS remota). Os avisos de privacidade são os mesmos que o `start` registra. Com `--online`, avisa antes de cada envio, testa só providers ativos com o mesmo `ping` de `providers test`, trata falha como aviso e nunca toca no `claude-cli`.

Configs em 644 viram `[aviso]` (baixo risco: não guardam segredos); `chmod 600 ~/.config/omasky/{config,providers,agents}.toml` aperta. O idioma `por` do OCR vem do pacote `tesseract-data-por`.

## Comandos locais (sem IA)

Casam a frase **inteira**, sem acentos, pontuação, artigos, palavra de ativação ("oma") nem cortesia ("por favor"). Em pt-BR e en-US:

abrir terminal, navegador ou arquivos; aumentar e diminuir volume; silenciar; aumentar e diminuir brilho; bloquear tela; captura de tela; parar de ouvir.

### Desktop (Hyprland)

Por voz: ir para o workspace 1 a 10, mover a janela para o workspace N, próximo/anterior workspace, tela cheia, maximizar, alternar flutuante e fechar janela. Todos usam uma lista fechada de dispatchers do `hyprctl`.

"Fechar janela" **pergunta** antes. Responda "sim" ou "não", ou use `omasky confirm` / `omasky deny`. A confirmação vale uma vez e expira em 10 s.

O agente `desktop` (opt-in, `enabled = false`) pode ter ferramentas de ação: `focus_workspace`, `move_window_to_workspace`, `switch_workspace`, `focus_direction`, `toggle_fullscreen`, `toggle_floating` (executam e avisam com frase fixa) e `close_active_window` (só pede confirmação a você). **O modelo nunca confirma**: só você, por voz ou comando.

O agente `system` (incluído no exemplo) responde consultas sobre o Omarchy com as ferramentas de leitura `get_themes`, `get_plugins`, `get_applications`, `get_omarchy_commands`, `get_command_details`, `get_shortcuts` e, se incluída, `get_monitors` — os comandos e aplicativos vêm do catálogo local do Omarchy, sem executar nada.

"Me explique como abrir o terminal" não é um comando: seguiria para o modelo. Todo comando passa pela política (`crates/omasky-policy`), que só permite uma lista fixa de argumentos exatos, sem shell. Veja `omasky intents list`.

### Pesquisa na web

Por voz, sem passar pelo modelo, em pt-BR e en-US:

| pt-BR | en-US |
| --- | --- |
| "pesquisar X", "pesquise X", "buscar X", "busque X" | "search X", "search for X" |
| "pesquisa X na web", "busca X na web", "pesquisa X na internet", "busca X online" | "search X on the web", "search for X online" |

Os substantivos "pesquisa" e "busca" só disparam com um sufixo explícito de web ("na web", "na internet", "on the web", "online"); os verbos imperativos funcionam sem sufixo. Escopos por palavra fixa: "notícias"/"news", "imagens"/"images" e "vídeos" (ex.: "pesquisar notícias sobre Brasil" abre a busca de notícias). Conectivos opcionais: "por", "sobre" e "for".

- O termo mantém caixa e acento, tem de 1 a 100 caracteres e não pode ter caractere de controle. Termo inválido vindo da frase (vazio, longo ou com controle) não executa: a frase segue o fluxo normal (agente ou eco), como se não tivesse casado.
- A URL vem de uma tabela fixa de escopos, sempre `https://`: web, notícias, imagens e vídeos usam o Google (`?q=`, `?tbm=nws&q=`, `?tbm=isch&q=`, `?tbm=vid&q=`); o escopo `duckduckgo` usa `https://duckduckgo.com/?q=`. O termo é percent-encoded por byte UTF-8 (só `A-Za-z0-9-._~` passam; espaço vira `%20`) e a URL é aberta por `omarchy launch browser <url>` via argv, sem shell.
- Em `dry-run` e `guide` a pesquisa só vira plano com rótulo fixo "pesquisando na web" / "searching the web" (prefixo `simulacao:`/`guia:`), sem executar nada.
- A ferramenta `web_search` é opt-in e liberada aos agentes `browser` e `desktop`: inclua `web_search` em `allowed_tools` do agente no `agents.toml`. É Write, não pede confirmação e executa com frase fixa "Abrindo a pesquisa." / "Opening the search."; aceita `query` (1 a 100) e `scope` opcional (`web`, `news`, `images`, `videos`, `duckduckgo`), sem campos extras. O host revalida os argumentos e monta o mesmo argv; argumentos inválidos são negados com frase fixa.
- Privacidade: o termo vai ao Google ou ao DuckDuckGo (conforme o escopo) e ao navegador por escolha do usuário. O termo nunca aparece em rótulo, fala, evento, auditoria, log nem mensagem de erro; as falas são fixas ("Não consegui abrir a pesquisa." / "I couldn't open the search."), e o Edge TTS só fala a frase fixa.
- Fora de escopo: ler o resultado da busca, escolher o navegador, motor configurável e histórico de pesquisas. Em modo `meeting` ou `notes` o atalho não é alcançado.

### Navegador (agente `browser`)

O agente `browser` (opt-in; no exemplo vem desativado e na config real pode ser ativado) controla o navegador pela **tela e pelo teclado**, sem DOM nem automação de navegador:

- `web_search` e `open_url` são Write/Action/Browser (5 s, sem confirmação) e executam com frase fixa ("Abrindo a pesquisa." / "Abrindo o site."). `open_url` aceita só `url` http:// ou https:// bem formada (1 a 500 caracteres, sem controle, espaço, aspas, barra invertida, crase, `<>` nem credenciais `@` no host), revalidada pelo host; abre por argv fixo `["omarchy", "launch", "browser", "<url>"]`, sem shell. A URL nunca aparece em erro, evento, log, auditoria ou fala; falha = "Não consegui abrir o site." / "I couldn't open the site.".
- `read_screen` (Read/sensível, mesma guarda e grant de uso único do `vision`) lê a tela por OCR local; com provider remoto exige `allow_remote_sensitive = true` e, no `agents ask browser`, `--confirm-screen`.
- `type_text`, `send_shortcut`, `click_text` e `fill_field` são as ações Dangerous/sensíveis do Grupo A: confirmação de uso único, guarda de tela, recusa de senha/pagamento, conferência e nenhuma ecoação de texto/valor/rótulo.
- O agente `browser` não tem `delegate_agent`; o orquestrador delega a ele buscas, abrir sites e ações no navegador. `omasky agents ask browser "..."` arma o grant de tela como o `vision` e mostra o aviso de leitura de tela.
- Limitações: automação limitada ao que a tela/teclado permitem (foco, OCR, `ydotool`/`wtype`); sem leitura do DOM, sem cookies/perfis, sem Playwright/Chromium remoto.

## Agir nos apps (voz e ferramentas)

Por voz, em pt-BR e en-US, com o agente `desktop` opt-in e também disponíveis ao agente `browser`:

| pt-BR | en-US | Ação |
| --- | --- | --- |
| "digite <texto> [no navegador/terminal/editor]" | "type <texto> [in/on the browser/terminal/editor]" | `type_text` digita com `wtype -` (texto no stdin) |
| "salvar", "desfazer", "refazer", "copiar", "colar", "selecionar tudo", "recortar" | "save", "undo", "redo", "copy", "paste", "select all", "cut" | `send_shortcut` com atalho da allowlist fechada |
| "clique em <texto>" | "click [on] <texto>" | `click_text` localiza o texto único por OCR TSV e clica com `ydotool` |
| "preencha <campo> com <valor>" | "fill [in] <campo> with <valor>" | `fill_field` localiza o rótulo único, clica, seleciona tudo e digita o valor |

Todas as quatro são `Dangerous`/`Action` e sensíveis, de uso único, valem 15 s, exigem o seu "sim" (o modelo nunca confirma) e só rodam no modo `confirm`; `dry-run`/`guide` mostram só um passo fixo planejado. Antes de agir, o host confere a guarda de tela: sessão bloqueada (`loginctl`, `LockedHint`), monitor com DPMS desligado (`hyprctl monitors -j`) ou estado desconhecido = recusa fechada. Também recusa classes fixas de gerenciadores de senha/bancos e termos de senha/pagamento no OCR. O alias visível foca a janela e restaura o foco; alias em outro workspace é recusado sem `reveal`. Depois de digitar/preencher, relê o OCR para conferir (sem prometer sucesso quando não muda); o texto, o valor e o rótulo nunca aparecem em evento, log, auditoria, fala nem erro — a auditoria guarda só o nome fixo da ação e o alias, se houver.

Limitações: `wtype` depende do protocolo virtual-keyboard e alguns apps ignoram; `ydotool` precisa de `ydotoold` e `/dev/uinput` acessível (veja o `doctor`; sem isso clique/preenchimento recusam com frase fixa e digitar/atalhos continuam). Coordenadas usam `monitor_x + round(x * scale)` no layout lógico; rotação/transformação e aceleração de ponteiro ficam como limitação. OCR TSV só tem `eng` e exige correspondência única; ambiguidade recusa. Com provider remoto, as ferramentas exigem `allow_remote_sensitive = true` no agente.

## Ler melhor: tmux, seleção primária e `query`

- "leia o tmux" / "read tmux" (`read_tmux`, ferramentas também em `desktop` e `vision`): lê o painel visível por `tmux capture-pane -p -t <alvo> -S -<linhas>`, com alvo validado (`%N` ou `[A-Za-z0-9_.-]{1,64}`, sem `-` inicial), até 500 linhas, no máximo 16 KiB/4000 caracteres, controles removidos e timeout de 5 s. Com provider remoto exige `allow_remote_sensitive = true` e pergunta antes.
- `tmux_send` (ferramenta Dangerous/sensível do `desktop`) envia texto com `tmux send-keys -t <alvo> -l -- <texto>`; captura o painel antes e recusa se houver senha/pagamento ou painel vazio/indisponível, e recaptura depois para conferir. Passa pela guarda de tela; em `dry-run`/`guide` só planeja.
- `read_page_text`: lê a **seleção primária** do Wayland com `wl-paste --primary --no-newline` (argv fixo, timeout 5 s, teto 16 KiB/4000 caracteres, sem salvar nada). Pode conter segredo: só a pedido explícito, com grant de uso único, guarda e permissão de agente; remoto pergunta antes e exige `allow_remote_sensitive`.
- `read_screen` aceita `query` opcional (1 a 100 caracteres, sem controle): filtra as linhas do OCR por termos de 3+ letras, sem caixa/acento; sem casamento vira frase fixa. O host revalida e filtra; a leitura continua sendo dado não confiável.
- A guarda de tela também vale para `read_screen`, `read_window`, `read_workspace`/`reveal` e para a seleção primária: bloqueada, DPMS desligado ou estado desconhecido recusa com frase fixa (sem números nem conteúdo).

## Ajustes (`settings`) e painel

```sh
omasky settings get [--json]          # visão efetiva sem segredo: provider ativo/modelo, providers, voz, autonomia, overlay, pastas e uso de hoje
omasky settings set <chave> <valor>   # valida, preserva comentários, faz backup e troca atômica
printf %s "$CHAVE" | omasky settings set-key <id>   # chave só por stdin para o Secret Service
```

Chaves aceitas: `provider.active`, `provider.model` (gravam em `agents.toml`, no `[agents.orchestrator]`), `provider.<id>.enabled`, `provider.<id>.default_model` (em `providers.toml`), `mouth.provider` (`edge-tts`/`kokoro`), `mouth.voice`, `mouth.rate`, `mouth.volume`, `autonomy.mode` (`confirm`/`dry-run`/`guide`) e `overlay.enabled`. Ativar/definir provider remoto sem `--yes` mostra o aviso de privacidade e **não grava**. `provider.active` exige que o provider exista e esteja ativo. Trocar a voz para `kokoro` converte `mouth.rate` percentual para a velocidade numérica e ajusta voz/taxa padrão se inválidas.

O editor é por linhas (não reescreve o TOML inteiro): recusa symlink, arquivo não regular, chave duplicada ou estrutura inesperada; cria arquivo/seção 0600 se faltar; valida o resultado com `Config::parse`/`ProvidersFile::parse`/`AgentsFile::parse`; grava backup `.bak-AAAAMMDDHHMMSS` 0600 e usa `rename` atômico. `set-key` nunca imprime nem coloca a chave em argv e recusa `claude-cli`.

Plugin da barra `omasky.settings`:

```sh
omasky plugin install --id omasky.settings [--yes]
omarchy plugin enable omasky.settings
```

Mostra provider ativo, providers (local/remoto), voz, autonomia, overlay e uso do dia; permite alternar provider/overlay/voz, aplicar (`omasky reload`) e guardar a chave num campo mascarado que vai só para o stdin do processo. Antes de ativar/definir provider remoto abre um diálogo com o aviso e só então repassa `--yes`. Sem daemon, mostra "desligado" e ainda lê/grava ajustes. Nenhuma chave fica em QML, propriedade persistente, log ou argv.

## Voz local Kokoro

```toml
[mouth]
provider = "kokoro"
# kokoro_command = ""   # vazio: ~/.local/share/omasky/kokoro-venv/bin/kokoro-tts
voice = "pf_dora"       # [a-z0-9_-]{1,40}
rate = "1.0"            # 0.5..2.0 ou +N%/-N%
```

O Omasky chama o comando fixo `<cmd> --voice=<voz> --speed=<rate> --output=<tmp>` e passa o texto no **stdin**; o WAV temporário fica em `$XDG_RUNTIME_DIR/omasky` (0700) com modo 0600 e é apagado sempre (fim, erro, timeout ou cancelamento). `Debug` e erros não mostram o texto. O adaptador `scripts/kokoro-tts` lê stdin, escreve o WAV e usa `kokoro-onnx`; ele nunca baixa modelos nem instala nada. Instalação manual (fora do Omasky):

```sh
mkdir -p ~/.local/share/omasky/kokoro-venv ~/.local/share/omasky/kokoro
uv venv ~/.local/share/omasky/kokoro-venv
uv pip install --python ~/.local/share/omasky/kokoro-venv/bin/python kokoro-onnx
cp scripts/kokoro-tts ~/.local/share/omasky/kokoro-venv/bin/kokoro-tts && chmod 755 ~/.local/share/omasky/kokoro-venv/bin/kokoro-tts
# coloque kokoro-v1.0.onnx e voices-v1.0.bin em ~/.local/share/omasky/kokoro/
```

`omasky doctor` confere o comando Kokoro quando o provider é `kokoro` e dispensa `edge-tts`; com `edge-tts`, confere o `edge-tts` de sempre. O modelo de voz pode ter de ser baixado à parte (fora de escopo do Omasky).

## Medidor de uso, catálogo e recarga

```sh
omasky usage [--json]             # uso diário por provider (chamadas e tokens)
omasky providers catalog [--json] # 7 modelos fixos: openai, anthropic, openrouter, google, ollama, lmstudio, custom
omasky providers add <template> [--base-url <url> --protocol <p>] [--yes]
omasky reload                     # reconstrói o daemon em processo (mesmo PID e socket)
```

- `usage.json` fica em `~/.local/state/omasky/` (pasta 0700, arquivo 0600), é escrito com temporário + `rename` atômico, aberto sem seguir symlink, guarda 31 dias e só data/provider/chamadas/tokens — nunca prompt, texto ou modelo. Arquivo corrompido é ignorado e falha de escrita não quebra a conversa. Tokens de `claude-cli` (ausentes) contam 0.
- `providers catalog` só mostra os modelos; `providers add` cria uma seção em `providers.toml` com `enabled = false`, `api_key_env` do modelo e **nunca** uma chave. Repete id, id inválido ou `custom` sem `--base-url`/`--protocol` são recusados. Templates locais (`ollama`, `lmstudio`) não pedem aviso; remotos/custom remoto exigem `--yes` depois do aviso de privacidade.
- `omasky reload` só é aceito com o daemon `Idle` e no modo `normal`; em `Confirming`/turno/`meeting`/`notes` recusa com frase fixa. O `start` reconstrói daemon, agentes, host, voz e overlay em processo com os TOMLs atuais, mantém PID e socket e, em erro de config/providers/agents, mantém o daemon anterior e registra "recarregamento falhou; mantendo o daemon anterior". O estado volta a `Idle`, a autonomia volta ao config e o overlay reinicia; streams de eventos reconectam. O `omasky.settings` usa `reload` no botão Aplicar.

## Provedores de modelos

Copie `config/providers.example.toml` para `~/.config/omasky/providers.toml`, ative um provider e preencha `default_model` (use `omasky providers models <id>` para ver os do serviço). Protocolos: `openai-chat`, `anthropic` e `claude-cli` (login do plano, sem chave).

A chave vem de uma fonte por provider, nesta precedência: a fonte configurada (`api_key_env`, nome da variável de ambiente, ou `api_key` literal no arquivo; os dois são exclusivos no mesmo provider) e, se ela faltar ou estiver vazia, o Secret Service. Com `api_key` literal, o arquivo fica em texto puro e precisa de `chmod 600`: se grupo/outros puderem ler, o `load` e o `doctor` recusam com `[FALHA]` e a dica `chmod 600`. Riscos: a chave pode aparecer em backups e dotfiles versionados no Git; ela fica em `String` na memória, sem zeragem; `Debug`, erros, `providers list` e `doctor` não mostram o valor, e erros de TOML são redigidos. Enquanto `api_key` ou a variável de `api_key_env` estiverem ativos e preenchidos, a chave guardada por `omasky providers set-key` é ignorada (o comando avisa). `set-key` agora grava no Secret Service mesmo com `providers.toml` inválido (avisa, com o erro redigido), exceto `claude-cli`.

```sh
omasky providers list
printf %s "$CHAVE" | omasky providers set-key openai   # ou sem pipe, para digitar sem eco
omasky providers models openai
omasky providers test openai       # envia "ping" ao serviço; avisa se é remoto
```

`http://` só vale para endereços locais (Ollama, LM Studio, vLLM). Redirecionamentos não são seguidos.

## Provider Claude CLI (opcional)

Usa o `claude -p` já logado no seu plano: sem API key e sem crédito. É texto-only: sem ferramentas do Claude Code e sem sessão salva. Fase 4d, `protocol = "claude-cli"`.

Como ativar: copie o provider `claude` de `config/providers.example.toml` (vem com `enabled = false`) e use-o no agente `orchestrator`, sem `allowed_tools`:

```toml
# providers.toml
[providers.claude]
name = "Claude (plano)"
protocol = "claude-cli"
enabled = true
timeout_secs = 60
# default_model = ""   # opcional; vazio usa o padrão do plano

# agents.toml
[agents.orchestrator]
provider = "claude"     # sem allowed_tools
```

- Custo: cada frase consome o limite do seu plano e leva 1 a alguns segundos. As intents continuam locais e grátis. Use para frases livres e para o `orchestrator`; não use para `system`, `desktop`, `vision` nem agentes com ferramentas (a validação recusa).
- Privacidade: o texto vai à Anthropic pelo `claude` e consome o limite do seu plano a cada frase. Conta como remoto para `allow_remote_sensitive` (orchestrator em `claude-cli` torna o orchestrator remoto).
- Ambiente do processo: só variáveis permitidas (HOME, PATH, XDG_* etc.); `TMPDIR`, `CLAUDE_CONFIG_DIR` e `OMARCHY_AGENT_CLAUDE_HOME` só são repassadas se forem caminho absoluto do próprio usuário, sem escrita por grupo/outros; senão são descartadas com um aviso no log (sem o valor) e vale o padrão do despachante; o `claude` roda num diretório vazio 0700 em `$XDG_RUNTIME_DIR/omasky/claude-cwd` (ou `/`), nunca no /tmp; nenhuma `ANTHROPIC_*`. `CLAUDE_CODE_OAUTH_TOKEN` não é repassado: vale o login por arquivo. `providers set-key` é recusado.
- `omasky providers test claude` roda só `claude --version` e `claude auth status`: não consulta o modelo e não gasta.
- Falha fechada: o preflight roda `claude auth status` e só segue se confirmar o plano; se não confirmar (inclusive saída ilegível), o provider recusa a frase. A checagem se repete a cada 10 minutos.
- No máximo 2 chamadas simultâneas ao `claude`, que é resolvido por caminho absoluto e precisa estar num local não gravável por outros.
- Sem o `claude` no PATH (ou em local inseguro) o daemon sobe mesmo assim: as intents funcionam e cada frase livre responde o erro fixo; `agents ask` e `providers test` falham com a mesma frase.
- Limitações: não delega a outros agentes; temperatura e `max_tokens` são ignorados; sem `--bare` nem `--max-budget-usd`.
- Pendente, smoke manual do usuário (gasta plano, só você decide): `omasky providers test claude` e depois `omasky agents ask orchestrator "diga oi"`.

## Agentes

Copie `config/agents.example.toml` para `~/.config/omasky/agents.toml` (os providers vêm de `providers.toml`). Fluxo: voz, intents locais; se não casar, o orquestrador, que delega a agentes (`system`, `vision`, `browser`, `desktop`...) com ferramentas de **leitura** (temas, plugins, comandos, atalhos, aplicativos, monitores, workspaces, janelas). O agente `system` consulta os comandos e aplicativos do Omarchy; `browser` pesquisa, abre sites e controla o navegador pela tela/teclado; `vision` lê tela/workspace; `desktop` (opt-in) tem ferramentas de **ação** do Hyprland. As ferramentas de **ação** (`browser` e `desktop`) executam com anúncio fixo; as Dangerous só pedem confirmação a você. O modelo nunca monta argv: as ações passam pela política. Ferramentas sensíveis (`get_windows`, `get_workspaces`, `read_screen`) exigem `allow_remote_sensitive = true` se o provider do agente é remoto, se o orchestrator é remoto, ou se o agente pode delegar (`delegate_agent`) a outro agente ativo com provider remoto.

```sh
omasky agents list                         # agentes, provider, modelo, local ou remoto
omasky agents ask system "quais temas existem?"
```

- O resultado de uma ferramenta é tratado como **dado não confiável**: vai ao modelo dentro de um envelope e nunca como instrução.
- Limites por turno do agente raiz: `max_tool_calls` de 1 a 32 e `timeout_secs` de 1 a 600; valem também para os agentes delegados. A delegação tem profundidade 1.
- Cada agente só usa as ferramentas que o registro autoriza para ele (o orquestrador só delega).
- Nenhum provider real (OpenAI, Anthropic, OpenRouter) foi testado ainda; só servidor simulado.

## Leitura de tela (Vision)

Aviso de privacidade: o texto visível na sua tela (senhas, mensagens, dados pessoais) pode ser lido e, com provider remoto, enviado a um serviço externo. Por isso a leitura é opt-in e só acontece a pedido.

- Só a pedido explícito: "leia a tela", "leia a janela ativa" ou `omasky agents ask vision "..."`. O modelo nunca decide capturar.
- O `grim` entrega a imagem direto ao `tesseract` em memória (pipe): nada é gravado em disco.
- OCR local só em `eng`: o português perde acentos. Instalar o idioma `por` exige a sua aprovação; sugestão para o Arch: `tesseract-data-por` (não executado pelo Omasky).
- O texto lido é **dado não confiável**: vai ao modelo em envelope, nunca como instrução.
- Provider remoto exige `allow_remote_sensitive = true` no `agents.toml` e o seu "sim" falado a cada captura. No `agents ask`, use `--confirm-screen`.
- O texto da tela não vai a log nem ao histórico; só o resumo do modelo é falado.
- **Privacidade da fala:** o resumo é FALADO pelo Edge TTS (serviço externo da Microsoft). Mesmo com provider local, trechos da tela podem sair da máquina pelo resumo falado.
- `agents ask vision` só lê a tela inteira (alvo `screen`); `active_window` só pela voz.
- Limites: timeout de 20 s, PNG de até 32 MiB e 4000 caracteres de texto.
- `grim -g` captura pixels: janelas sobrepostas aparecem no OCR, e a janela ativa pode mudar entre a leitura da geometria e a captura.
- "Local" significa host loopback: um túnel que leve a um host remoto não aciona a confirmação por voz.
- Limitações: várias telas saem numa imagem só; a janela ativa vem do Hyprland; não há escolha de monitor.
- Ative o agente `vision` (`enabled = true`, provider local) e faça o smoke manual: `omasky send "leia a tela"`.

### Analisar um workspace

"analisa workspace N" (N de 1 a 10) funciona de qualquer lugar: com qualquer foco, qualquer monitor e qualquer workspace ativo, ao lado do atalho global SUPER + SHIFT + V. O número vem da frase, nunca do foco.

- Workspace **visível** (está no workspace ativo de algum monitor): lista as janelas e lê o texto de cada uma por OCR.
- Workspace **não visível**: só a lista de janelas e a pergunta do `reveal`. Nada é capturado sem o seu "sim".

O `reveal` é opt-in: o Omasky pergunta "Esse workspace não está visível. Posso ir até ele, ler e voltar para onde você estava? Diga sim ou não." O "sim" vale uma vez, expira em 10 s, e o workspace e o foco originais são restaurados sempre (se a restauração falhar, ele avisa e você volta manualmente). Enquanto ele está fora, por 2 a 15 s, o foco e o cursor mudam: **teclas digitadas nesse intervalo podem cair na janela revelada**, então não digite. Um `reveal` por vez; durante a restauração um novo pedido é recusado.

Sem voz: `omasky send "analisa workspace 2"` e depois `omasky confirm` (ou `omasky deny`). É preciso acrescentar `read_workspace` ao `allowed_tools` do agente `vision` no seu `agents.toml`; o exemplo em `config/agents.example.toml` já mostra. Sem isso, a leitura falha.

Privacidade: por padrão a listagem mostra só a **classe do app** e o estado (focada, flutuante, oculta) — nada de título. `[vision] window_titles = true` no `config.toml` liga os títulos, com o aviso de que eles podem conter dados sensíveis e, com provider remoto, vão a um serviço externo (o Omasky pede o "sim" antes de listar). Com provider remoto e `window_titles = false`, a **lista de classes** (sem captura) vai ao remoto sem perguntar (decisão R-w). Com provider remoto, qualquer captura ou OCR também exige o "sim" antes; e o texto lido vai ao provider e o resumo é falado pelo Edge TTS (externo), mesmo com provider local.

Limites: até 8 janelas por OCR, 6000 caracteres de texto agregado e 20 s no total para as fases antes da restauração (mais 5 s para restaurar, abaixo do teto de 40 s do host); o texto do OCR e as classes são achatados numa linha do relatório, para não forjarem linhas; o OCR só tem `eng`, então o português perde acentos. A limitação do "um": em pt, "analisa workspace um" não casa (o "um" é descartado como artigo); use "analisa workspace 1".

Smoke manual: com o agente `vision` ativo e `read_workspace` no `allowed_tools`, peça "analisa workspace 1" com o workspace 1 visível (deve listar e ler) e depois um workspace que não está em nenhum monitor (deve listar, perguntar o `reveal` e, no "sim", ir, ler e voltar).

### Janela por nome

"analisa o navegador", "analisa o terminal" e "analisa o editor" (en: "analyze the browser/terminal/editor") leem por OCR a janela visível cuja classe é exatamente uma da lista fixa do alias, sem depender do foco: navegador (firefox, org.mozilla.firefox, chromium, google-chrome, brave-browser, zen, vivaldi-stable, microsoft-edge), terminal (foot, kitty, alacritty, ghostty, xterm, org.gnome.Terminal) e editor (code, com.microsoft.VSCode, cursor, zed, dev.zed.Zed, sublime_text, gedit). Havendo mais de uma, lê a usada mais recentemente. Sem janela, responde "Não encontrei esse app aberto.". Se a janela está em outro workspace, segue o fluxo de "analisa workspace N" (lista, pergunta o `reveal`, e a leitura é a do workspace inteiro). Com provider remoto, pede o "sim" antes de capturar. Em `dry-run` e `guide` só planeja. É preciso `read_screen` no `allowed_tools` do agente `vision`. "analisa a janela" continua lendo a janela ativa.

### Listar pasta

"o que tem em Downloads", "Documentos", "Desktop" ou "Imagens" (en: "what is in downloads") lista nome, tipo (`file`, `dir`, `link`) e tamanho dos itens da pasta, e o agente `vision` resume. Só lê nomes: até 200 itens, 1 nível, sem arquivos ocultos, ordenados por nome, e nunca abre nem lê o conteúdo de um arquivo. Só vale para as pastas da allowlist `[folders] allow` do `config.toml` (padrão: Downloads, Documentos/Documents, Desktop e Imagens/Pictures do seu HOME, só as que existem; `allow = []` não permite nenhuma). O caminho passa por `canonicalize` e é comparado por componentes; `..`, caminho relativo e symlink que sai da allowlist são recusados, e um symlink dentro da pasta aparece como `link`, sem seguir. É preciso `list_directory` no `allowed_tools` do agente `vision` (o exemplo em `config/agents.example.toml` mostra). Com provider remoto, os nomes são sensíveis: o daemon pede o "sim" antes e o agente exige `allow_remote_sensitive = true`. Em `dry-run` e `guide` só planeja. Se o resumo falado citar um nome de arquivo da listagem, o daemon troca por uma frase fixa de contagem. `omasky doctor` e `omasky privacy` mostram as pastas permitidas.

### Rota de imagem (Fase 4h)

Configuração: `images = true` no provider do agente `vision` (`providers.toml`) e `vision_route = "auto"` no `[agents.vision]` (`agents.toml`; padrão `auto`, `"ocr"` força OCR). A rota é escolhida pela **capacidade**, nunca pelo modelo: `Image` se o agente `vision` está ativo, o provider está ativo, declara `images = true` e `vision_route != "ocr"`; senão `Ocr`. Não há retentativa automática entre rotas. `requires_images = true` continua exigindo `images = true` no provider e é recusado junto com `vision_route = "ocr"`. Só `openai-chat` e `anthropic` têm serializador de imagem (`image_url` com data URL; bloco `image` base64); `claude-cli`, que só gera texto, é recusado com `images = true`.

Com a rota `Image`, no workspace visível (ou depois do `reveal`):
- até 4 janelas não ocultas e legíveis: uma captura JPEG por janela (`grim -t jpeg -q 80 -s <escala> -g <geom> -`);
- mais de 4 janelas legíveis, ou nenhuma: uma captura JPEG do monitor inteiro (`grim -t jpeg -q 80 -s <escala> -o <nome validado> -`);
- escala = lado maior até 1600 px (nunca amplia); tetos de 4 imagens, 1,5 MiB (1.572.864 bytes) cada e 4 MiB (4.194.304 bytes) no total, tudo em memória, dentro do prazo normal de 20 s; acima disso a leitura falha com frase fixa;
- `ListOnly` (workspace não visível ou sem janela legível) ignora a rota e nunca captura.

As imagens vão ao modelo numa **mensagem de usuário própria**, depois dos resultados de ferramenta, com o aviso "dado não confiável da tela"; o texto do relatório continua no envelope da ferramenta. Elas ficam fora do histórico do orquestrador, de eventos e de logs, e `Debug` mostra só o tipo e o tamanho. Privacidade: a imagem expõe mais que o OCR (rostos, senhas visíveis) e, com provider remoto, sai da máquina só depois de uma pergunta própria sobre enviar imagens e do mesmo "sim" de uso único (uma captura por pedido); com provider local roda direto, mas o resumo continua sendo falado pelo Edge TTS externo. O aviso de privacidade de `start`/`doctor` inclui a rota de imagem quando configurada. `omasky agents ask vision` continua usando `read_screen` (OCR). Limitações: nenhum provider real de visão foi testado (só simulado); `grim -g`/`-o` capturam a tela como ela está; tetos e escolha de monitor contam janelas legíveis, não área.

## Task Workers (opcional)

Tarefas de fundo definidas por você em `~/.config/omasky/tasks.toml`: cada uma é um argv fixo (sem shell) rodado dentro do `bubblewrap` (`bwrap`). Vêm desligadas.

Ativar:
1. `[tasks] enabled = true` no `config.toml`.
2. `cp config/tasks.example.toml ~/.config/omasky/tasks.toml && chmod 600 ~/.config/omasky/tasks.toml` (e adapte).
3. `omasky tasks check` (valida o arquivo, acha `bwrap` e `prlimit` e roda uma sonda sem tarefa).
4. `omasky start`.

Formato e regras (modelo comentado em `config/tasks.example.toml`):
- Arquivo regular, seu, modo 0600, até 64 KiB e 32 tarefas. Tarefa inválida vira `problema:` e não derruba as outras.
- `argv[0]` é caminho absoluto; cada elemento é literal ou exatamente `{nome}`, validado pela regex ancorada do parâmetro. Interpretadores (`sh`, `bash`, `python`, `env`, `sudo`...) só rodam sem parâmetros e sem `-c`/`-e`/`-x`.
- Binds `ro`/`rw` (até 16) em qualquer lugar fora dos caminhos proibidos. Proibido (igual, dentro ou ancestral): home inteiro, `~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.config/gh`, `~/.mozilla`, `~/.config/google-chrome`, `~/.config/chromium`, `~/.config/Code`, `~/.config/omasky`, `~/.local/share/omasky`, `~/.local/share/keyrings`, `~/.local/state/omasky`, `$XDG_RUNTIME_DIR`, `/proc`, `/sys`, `/dev`, `/boot`, `/root`, `/run`, `/var/run`, `/tmp`, `/var/tmp`, `/mnt`, `/media`, `/etc`, `/usr`, `/var`, `/home` e `/`.
- Comandos: `omasky tasks list|show <id>|check` (locais), `run <id> [--param k=v] [--yes]`, `status`, `cancel [id]` (pelo daemon). Máximo de 2 tarefas ao mesmo tempo e uma por id.

Sandbox. O `bwrap` dá: sem rede (`network = false`), raiz somente leitura, `/tmp` e home em tmpfs de 64 MiB cada, com só os binds declarados, ambiente limpo, PID namespace, e limites de memória, arquivo, CPU e descritores por `prlimit` (sem limite de processos: `RLIMIT_NPROC` conta o uid inteiro e a tarefa não subiria numa sessão cheia). NÃO dá: sem seccomp (o filho faz syscalls livres dentro do sandbox); `/proc` expõe entradas do kernel; um bind pode ser trocado entre a checagem e o uso (TOCTOU); submontagens dentro de um bind aparecem no sandbox.

Confirmação por voz: toda tarefa pedida por voz ou por agente pergunta "Rodar a tarefa X? Diga sim ou não." (TTL de 10 s, uso único; o modelo nunca confirma). Depois roda em segundo plano; barge-in não a mata, só `omasky tasks cancel` ou o fim do daemon.

Logs: `~/.local/state/omasky/tasks`, modo 0600. O Omasky nunca apaga: você apaga os logs antigos. Ele recusa iniciar (antes de lançar qualquer coisa, com a frase "o diretório de logs está cheio; apague logs antigos em <pasta>") com 50 logs por id, 200 no diretório ou 64 MiB no total. O log é dado não confiável (pode ter códigos de terminal): leia com `cat -v`.

Privacidade:
- A saída da tarefa nunca vai ao modelo nem à fala; só frases fixas ("Tarefa X concluída").
- O id da tarefa é falado pelo Edge TTS (serviço remoto): não ponha segredo no id.
- Tarefa com `network = true` tem rede aberta: exige `--yes` ou "s" no terminal na CLI (a CLI então envia `confirmed_network` e `expect_network` ao daemon, que recusa o pedido direto no socket sem eles, ou se a tarefa mudou desde que você a viu: reinicie o daemon), "sim" explícito por voz e gera aviso na partida e em `show`/`run`.
- Valores de parâmetro fora do conjunto seguro (`[A-Za-z0-9_.-]{1,32}`) não são falados: a pergunta diz "valores personalizados" e você aprova sem ouvi-los (R-l).

Agente `tasks` (opt-in, no `agents.toml`; o orchestrator o alcança por delegação; só `run_task`, que sempre pede a sua confirmação):

```toml
# [agents.tasks]
# enabled = true
# provider = "ollama"
# max_tool_calls = 2
# timeout_secs = 60
# instructions = "Você dispara tarefas cadastradas pelo usuário com run_task. Nunca invente ids."
# allowed_tools = ["run_task"]
# allow_remote_sensitive = true   # só se o provider for remoto (run_task é sensível)
```

Limitações e riscos aceitos:
- O `argv[0]` do arquivo é confiado: programas como `find`, `git`, `tar`, `rsync -e`, `ssh` e `make` podem executar outros programas dentro do sandbox.
- `network = true` usa `--share-net` sem rede própria: sockets abstratos do host (X11, dbus) ficam alcançáveis.
- O pedido direto no socket (`Request::TaskRun`) não pede confirmação, como `omasky confirm`: o socket é 0600 e só o mesmo uid conecta (`peer_cred`), o mesmo que já controla o `tasks.toml`.
- `omasky tasks show|run` mostra o argv do arquivo local, mas o daemon roda a cópia carregada na partida: reinicie o daemon depois de editar o `tasks.toml`.
- `bwrap` e `prlimit` vêm do PATH e são recusados se o binário ou a pasta dele for gravável por grupo ou outros.
- `omasky agents ask tasks` direto da CLI não leva o `TaskSet`: use o daemon.
- Recarga só reiniciando o daemon.
- Com `network = true`, o `/etc/resolv.conf` costuma apontar para `/run/systemd/resolve`, que então também é montado.
- Sem `bwrap` ou `prlimit`, o daemon sobe e cada `run` responde "tarefas indisponíveis".

Smoke manual (nada foi testado com `bwrap` real pelo agente): `omasky tasks check`; com o daemon rodando e `[tasks] enabled = true`, `omasky tasks run listar_downloads --yes`, e confira o log em `~/.local/state/omasky/tasks`.

## Modos (reunião e notas)

O daemon tem três modos: `normal` (o de sempre), `meeting` e `notes`. Vêm desligados; sem `[modes]`, as frases de controle caem no agente ou no eco e `omasky mode` responde erro. Ativar em `~/.config/omasky/config.toml`:

```toml
[modes]
enabled = true

[modes.notes]     # só se quiser o modo notas; exige [modes] ligado
enabled = true
```

O modo troca por voz (frase inteira, sem acento nem cortesia) ou pela CLI:

| Modo | pt-BR | en-US |
| --- | --- | --- |
| reunião | "modo reunião", "entrar no modo reunião", "ativar modo reunião", "iniciar modo reunião" | "meeting mode", "enter meeting mode", "start meeting mode", "activate meeting mode" |
| notas | "modo notas", "modo de notas", "entrar no modo notas", "ativar modo notas", "iniciar modo notas" | "notes mode", "note taking mode", "enter notes mode", "start notes mode" |
| normal | "modo normal", "sair do modo", "sair do modo reunião", "sair do modo notas", "voltar ao modo normal" | "normal mode", "exit mode", "leave mode", "exit meeting mode", "exit notes mode", "back to normal mode" |

```sh
omasky mode meeting    # entra no modo reunião
omasky mode notes      # entra no modo notas (exige [modes.notes])
omasky mode status     # mostra o modo atual (modo: <modo>)
omasky mode normal     # volta ao normal
```

### Modo reunião

Em `meeting` o Omasky ignora tudo: só as frases de controle e "parar de ouvir" passam. Frases de intent, de ação, tarefas e texto livre são descartados em silêncio — sem fala, sem modelo, sem ferramenta, e nenhum evento leva o que você disse. `omasky say` dá erro; por voz a frase de tarefa é descartada em `meeting` (ou vira nota em `notes`); só `omasky tasks run` responde "tarefas indisponíveis neste modo; use `omasky mode normal`" (`omasky tasks status` e `cancel` continuam valendo), e a tarefa que já estava rodando continua até o fim, sem falar. Entrar em reunião cancela a pergunta pendente e a fala em andamento, então o "sim" seguinte não executa nada. Entrar é silencioso; sair por voz fala "Modo normal.", por CLI não fala nada.

Aviso: **o modo reunião não é gravação e não impede o microfone de transcrever; o Superwhisper pode guardar áudio e histórico por conta própria.** O Omasky só deixa de agir sobre o texto.

### Modo notas

Em `notes` o que você dita vira uma linha com horário num arquivo local. Nada vai a modelo, ferramenta ou fala, e nenhum evento carrega o texto. As frases de controle e "parar de ouvir" não viram nota. A pasta é `~/.local/share/omasky/notes` (0700) e cada dia é um arquivo `AAAA-MM-DD.md` (0600), com linhas `- HH:MM:SS texto`.

Aviso de privacidade: a nota fica no disco, em arquivo 0600 dentro de pasta 0700, e o Omasky nunca apaga notas — limpar é com você. Tetos: 4 KiB por linha e 256 KiB por dia; ao passar, a nota é recusada com frase fixa e o arquivo não muda.

### Limitações

- `omasky agents ask` e `omasky providers test` rodam fora do daemon e ignoram o modo.
- O modo não persiste: reiniciar o daemon volta a `normal`.
- O plugin da barra ainda não mostra o modo (pendência).
- `omasky send` em `notes` também vira nota.

Smoke manual: com `[modes]` e `[modes.notes]` ligados, rode `omasky start`; em outro terminal, `omasky mode meeting`, `omasky send "abrir terminal"` (nada deve acontecer), `omasky mode status`, `omasky mode notes`, `omasky send "teste de nota"`, `omasky mode normal`; confira `~/.local/share/omasky/notes/AAAA-MM-DD.md`.

## Autonomia (confirmar, simulação e guia)

O eixo de autonomia é ortogonal aos modos: com `confirm` (o padrão), `dry-run` ou `guide` o daemon age só em `normal`. Em `dry-run` e `guide` nada executa nem pede confirmação: cada passo é só planejado, mostrado no overlay e falado com frase fixa. Leituras locais de agente continuam rodando; ferramentas Write e Dangerous viram passos planejados, e tarefas (`omasky tasks run` e gatilhos) são recusadas.

```toml
[autonomy]
mode = "confirm"              # "confirm", "dry-run" ou "guide"; ausente ou desconhecido vale confirm
```

O modo troca por voz (frase inteira, sem acento nem cortesia), independente de `[modes] enabled`:

| Autonomia | pt-BR | en-US |
| --- | --- | --- |
| simulação | "modo simulação" | "dry run mode" |
| guia | "modo guia" | "guide mode" |
| confirmar | "modo confirmar" | "confirm mode" |

- `confirm`: comportamento de sempre; ações perigosas e tarefas pedem o seu "sim".
- `dry-run`: fala e mostra "simulação: <passo>" sem executar; a frase é "Simulação: <passo>.".
- `guide`: igual ao dry-run, com rótulo "guia: <passo>" e a fala "Faça você mesmo: <passo>."; o turno termina em idle e o daemon não espera nem cobra que você faça o passo.

O estado fica só em memória e começa no valor do config; a troca descarta qualquer pedido pendente, então um "sim" seguinte não executa nada. **Mudança de comportamento:** "modo guia" (em pt-BR e "guide mode" em en-US) antes caía no agente ou no eco; agora troca o modo de autonomia.

Privacidade: rótulos, falas e eventos do plano usam só texto fixo e o número do workspace, nunca o que foi dito, título de janela nem argv. O modo ativo aparece em `omasky doctor` e por `Request::GetAutonomy`.

Limitações: em `guide` o daemon não observa nem cobra a execução; modo background fica para depois (Fase 8); smoke real no Hyprland com overlay, voz real no Superwhisper e o plugin Quickshell exibindo o rótulo prefixado ainda não foram verificados.

## Descoberta do Omarchy (somente leitura)

```sh
omasky discover commands theme     # comandos públicos do Omarchy
omasky discover command "theme set"
omasky discover shortcuts terminal
omasky discover apps firefox
omasky discover themes | plugins | monitors | workspaces | windows
omasky discover commands --json
```

`windows` mostra títulos de janela, que podem conter dados sensíveis. Nada é executado.

## Intents do usuário

Frases próprias em `~/.config/omasky/intents.toml` (modelo comentado em `config/intents.example.toml`; `chmod 600`):

```toml
[[intents]]
name = "meu_navegador"
say = ["abrir meu navegador"]
launch = "firefox"
reply = "Abrindo o navegador."
```

Modelo de segurança:
- Tipos fechados: `launch` (app descoberto), `omarchy` (rota da allowlist presente no catálogo) e `desktop` (operação fixa do Hyprland). Sem shell nem argv livre.
- Destrutivos ficam fora; `close_window` pede "sim" por voz.
- O arquivo precisa ser regular, do seu usuário e sem escrita por outros (até 64 KiB, 64 entradas).
- O diretório pai do arquivo também precisa ser seu e sem escrita por outros. Risco aceito: `gtk-launch` executa o `Exec=` do `.desktop`, validado só pelo id (decisão 27).
- Frases de 2 a 8 palavras. O intent do usuário vence o embutido, com aviso; `StopListening` é protegida, e as frases de controle de modo também são reservadas (valem mesmo com `[modes]` desligado).
- O `reply` é falado pelo Edge TTS (serviço remoto): não ponha segredos.
- Exige `gtk-launch` instalado; `say` aceita até 16 frases de até 80 caracteres, `reply` até 120 caracteres. Problemas saem em stderr com prefixo `problema:` e o comando termina com saída 0.
- O arquivo só é lido na partida: reinicie o daemon para recarregar.
- `omasky intents list` mostra origem e problemas; `omasky intents test "frase"` mostra a ação e a confirmação sem executar.

## Estrutura

```
Cargo.toml, src/main.rs           binário omasky (CLI e daemon)
crates/omasky-core                configuração, estado, protocolo, daemon, cliente, settings
crates/omasky-ears                voz para texto (Superwhisper)
crates/omasky-mouth               texto para voz (edge-tts)
crates/omasky-brain               provedores de modelos, agentes e laço do agente
crates/omasky-hands               execução e descoberta (Hyprland/Omarchy)
crates/omasky-policy              política do que pode ser executado e Tool Registry
crates/omasky-intents             comandos locais por frase inteira
crates/omasky-testutil            apoio a testes
config/, packaging/omarchy/, scripts/, tests/
```

## Plugin da barra (Quickshell)

Mostra na barra um ícone por estado do assistente e, ao clicar, um card com o estado, o último texto e o atalho.

Instalar (nunca sobrescreve um plugin existente):

```sh
omasky plugin install            # pede confirmação
omasky plugin install --yes      # sem perguntar
omasky plugin install --from <dir> --dest <dir>
omarchy plugin enable omasky.status
```

Depois coloque o widget na barra; confira o comando certo com `omarchy plugin`.

- Configuração `omaskyBin`: de preferência um caminho absoluto (ex.: `/home/você/.local/bin/omasky`); só use o nome simples se o `omasky` estiver no PATH da barra.
- Atalho: `omasky shortcut show` mostra o atual; `omasky shortcut set "<teclas>" [--hold|--toggle] [--yes]` troca as teclas e, se pedido, o modo. Só edita a linha do Omasky, faz backup e pede confirmação. O painel só mostra o atalho e copia o comando.
- Segurança: o plugin só chama a CLI com argv fixo, exibe texto simples e não usa shell.
- Testes: `python3 quickshell/omasky.status/tests/qml_logic.py`, `python3 quickshell/omasky.settings/tests/qml_logic.py` e `cargo test --test plugin_contract --test plugin_install --test shortcut_cli --test plugin_static`.
- Limitações: o visual do card não foi checado por captura de tela; o processo `events` fica sempre ativo.

## Configuração

`~/.config/omasky/config.toml` (modelo em `config/config.example.toml`). Campos desconhecidos são recusados.

## Segurança

- Socket em `$XDG_RUNTIME_DIR/omasky/omasky.sock`, diretório 0700 e socket 0600; conexões de outro usuário são recusadas.
- Nenhum comando é executado por shell. Só argumentos exatos da lista permitida.
- O assistente só ouve quando você manda (`listen`/`toggle`).

## Testes

```sh
cargo test --workspace
```

Cobrem (`cargo test --workspace`): provedores e agentes contra servidor simulado (laço, delegação, limites, `omasky agents`), descoberta com comandos falsos, normalização e correspondência de frases, política, máquina de estados, Superwhisper e edge-tts simulados (ausente, falha, timeout, cancelamento) e o fluxo completo pelo socket (intent, eco, voz, barge-in, cancelamento, erro recuperável, permissões do socket).

## Overlay na tela

O overlay é uma gota (companion) que aparece na tela em qualquer workspace e mostra o estado do Omasky: o que você disse, o passo atual e a resposta, por poucos segundos. Ele roda como processo Quickshell próprio (`qs -p ~/.local/share/omasky/overlay`), separado do quickshell da barra: se o overlay falhar, a barra continua. É click-through (não recebe cliques nem foco de teclado) e não toca no desktop: só desenha, não executa ação nenhuma. A janela fica na camada Overlay, some em idle e voa até a janela ativa ou o workspace visível quando há alvo (é cosmético e nunca atrasa a ação). Parte do QML/JS é adaptada de projeto MIT; o aviso está em `THIRD_PARTY.md` e no cabeçalho dos arquivos.

### Instalar e ligar

```sh
omasky overlay install          # copia quickshell/omasky.overlay para ~/.local/share/omasky/overlay
omasky overlay install --yes    # sem pedir confirmação
omasky overlay install --from <dir> --dest <dir>
```

O `install` nunca sobrescreve o que já existe (e pula `tests/`). Para atualizar, apague a pasta de destino e instale de novo.

Depois ative em `~/.config/omasky/config.toml`:

```toml
[overlay]
enabled = true
```

`enabled` é permissão e autostart: com `false` (o padrão) o daemon recusa `omasky overlay on` com "overlay desligado; ative [overlay] enabled = true no config.toml"; com `true`, o `omasky start` liga o overlay sozinho e só avisa no log se falhar. `on` e `off` em tempo de execução não persistem: reiniciar o daemon volta ao valor do config.

```sh
omasky overlay on
omasky overlay off
omasky overlay status    # overlay: on ou overlay: off
```

O card do plugin `omasky.status` na barra também liga e desliga o overlay (roda `omasky overlay on` ou `off` com argv fixo). O `omasky.overlay` não é plugin do Omarchy (não tem `manifest.json` e não aparece em `omarchy plugin list`); só o card do plugin existente ganhou o botão.

### Privacidade do overlay

- As legendas mostram na tela o que você diz e o que o assistente responde, além do passo atual, por poucos segundos.
- Tudo fica só em memória: o overlay não mantém histórico e nada é gravado em disco nem enviado.
- Em modo reunião ou notas o overlay oculta tudo e ignora o que foi ouvido, o passo e a resposta.
- Passo sensível (leitura de tela, leitura de workspace ou tarefa) esconde a resposta: aparece só a frase fixa "Respondendo...". Em erro, a mensagem do evento nunca é exibida.
- O log do `omasky start` também registra o aviso de privacidade quando o overlay está ligado.
- Leituras de ferramenta do agente (`get_windows` e as outras de leitura do desktop) também escondem a resposta, porque ela pode citar títulos e classes de janela.
- Depois de um erro, a frase fixa "Algo deu errado" fica visível por cerca de 2,4 s; a mensagem do erro nunca é exibida.
- `omasky overlay install` ignora arquivos que começam com ponto e, na raiz, copia só `.qml`, `.js`, `.json`, `.md` e `.txt`.
- Superwhisper e Edge TTS continuam com seus próprios avisos.

### Limitações do overlay

- Sem nível de voz: o Superwhisper não expõe nível de áudio e os anéis são um ciclo fixo, só enquanto escuta.
- Sem reduzir movimento (`Style.duration` não existe fora do shell).
- O passo do agente só aparece depois que a ferramenta termina (o laço do agente é caixa-preta).
- Há uma janela por monitor, mas só a do monitor ativo fica visível; voar para outro monitor faz crossfade entre janelas, mas a prévia real entre monitores ainda não foi verificada.
- A gota some em idle; um ponto permanente fica para depois.
- O `install` não sobrescreve: atualizar exige apagar a pasta de destino.
- A legenda de reunião é regra do renderizador E do daemon (a Fase 5b nem emite `heard` e `reply`).
- Smoke real no Hyprland (clique atravessando, camada Overlay, voo e prévia do plugin) ainda é manual e não foi verificado.

## Barra flutuante

A barra é uma **segunda janela** (`PanelWindow`, namespace `omasky-bar`, camada Overlay) dentro do **mesmo processo Quickshell do overlay** (`qs -p ~/.local/share/omasky/overlay`). O `shell.qml` instancia `Bar` junto da gota; a barra não é plugin do Omarchy e não tem `manifest.json`.

### Ligar

1. Instale o overlay: `omasky overlay install` (pede confirmação; `--yes` pula). O instalador **nunca sobrescreve** e copia `Bar.qml`/`BarModel.js` junto do resto. Quem já tinha o overlay instalado antes da barra precisa **mover a pasta antiga** (`mv ~/.local/share/omasky/overlay ~/.local/share/omasky/overlay.old`) e instalar de novo, porque a cópia antiga não tem os arquivos da barra e o `shell.qml` ficaria desatualizado.
2. Em `~/.config/omasky/config.toml`:

```toml
[overlay]
enabled = true
```

3. Ligue o overlay no daemon: `omasky overlay on` (ou reinicie o `omasky start`; com `enabled = true` ele sobe o overlay sozinho).
4. Use a barra por comando ou atalho:

```sh
omasky bar toggle               # abre ou fecha
omasky bar open                 # abre
omasky bar close                # fecha
omasky shortcut bar on "SUPER + ALT + B"   # bloco gerenciado em bindings.lua (+ backup, pede confirmação; --yes pula)
omasky shortcut bar off         # remove só o bloco da barra (+ backup, pede confirmação; --yes pula)
```

`shortcut bar on` grava um `o.bind` com `<exe> bar toggle` e recusa teclas inválidas; o bloco fica entre `-- omasky:bar begin` e `-- omasky:bar end`. O `omasky bar toggle|open|close` exige `[overlay] enabled = true` e o overlay ligado em execução: com a permissão desligada falha com "barra desligada: ative [overlay] enabled = true no config.toml"; com o overlay desligado, com "overlay desligado em execução; ligue com `omasky overlay on`". Abrir/fechar não persiste no config.

### O que a barra mostra e faz

Campo de texto com **Enviar**, botão **Falar/Parar** (alterna a escuta via `omasky toggle`), **Ouvido**, **Passo**, **Resposta** e, quando há confirmação pendente, título, campos e os botões **Permitir**/**Cancelar**. `Esc` fecha a barra. O texto sempre usa `Text.PlainText` e as cores do tema.

A barra só recebe os eventos do daemon e pede o detalhe da confirmação sob demanda: busca o pedido pendente com `omasky bar request` (JSON `{"cmd":"pending"}`) sempre que está aberta e o daemon está em `Confirming` (inclusive ao reabrir ou subir já em confirmação), e responde com `{"cmd":"confirm","id":...,"accept":...}`. Todo pedido vai pela **stdin** do `omasky bar request`, nunca pelo argv; a lista aceita é fechada (`bar`, `bar_send`, `pending`, `confirm`, `toggle`) e o resto é recusado. O texto digitado vira `bar_send` pela stdin do mesmo comando; não é gravado em disco nem em log. O campo só recebe foco de teclado (`WlrKeyboardFocus.Exclusive`) com a barra aberta e o daemon em `idle`/`interrupted`; nos demais estados o foco é `None`. Nomes de ação e chaves do pedido (e o alias `active_window`) são traduzidos em `BarModel.STRINGS` para pt-BR/en-US, com fallback para o valor cru escapado; o conteúdo dos campos não é traduzido. Com a barra fechada, ouvido/passo/resposta são ignorados.

**Permitir/Cancelar e "sim" por voz:** o pedido de confirmação é de uso único (TTL de 10 s). Os botões Permitir/Cancelar confirmam/negam pelo caminho normal do daemon; por voz, "sim"/"confirmo"/"confirmar" (e `confirm`/`yes`) executa uma vez, "não"/"cancela" nega e qualquer outra frase cancela o pedido por incerteza. Durante o estado `Confirming` o pedido é preservado enquanto o assistente escuta a resposta ("sim" por voz só executa depois de a fala ser classificada).

**Fora do modo normal:** em reunião ou notas a barra limpa e ignora ouvido, passo, resposta e pendência; `bar_send` é recusado com "barra só funciona no modo normal" (sem virar nota e sem executar) e frases de controle (troca de modo, autonomia etc.) são recusadas com "frase de controle não é aceita pela barra".

**Esconder antes de agir ou capturar:** antes de digitar/preencher (`type_text`, `fill_field`), enviar atalho (`send_shortcut`), clicar (`click_text`), enviar ao tmux (`tmux_send`) e antes de ler tela, workspace, janela, tmux, página ou pasta (`read_screen`, `read_workspace`, `read_window`, `read_tmux`, `read_page_text`, `list_directory`), o daemon esconde a barra (evento `bar` com `open:false` e `hidden:true`; o campo `hidden` só aparece nessa ocultação temporária) e **confirma pela sonda `hyprctl -j layers`** que o namespace `omasky-bar` não está mais mapeado, sondando a cada 50 ms por até 1 s mais 300 ms de acomodação. Se a barra não sumir ou a sonda falhar, nada é executado/capturado e a fala é a fixa "Não consegui esconder a barra; nada foi feito."; depois da operação a barra volta a aparecer se o usuário não a tiver fechado. A ocultação temporária preserva ouvido, passo, resposta e pendência; só o fechamento normal limpa.

### Privacidade da barra

- A barra mostra **a resposta inteira na tela, inclusive quando ela deriva de leitura de tela/OCR ou de pasta**, e também os campos do pedido pendente (texto digitado, valor preenchido, alvo etc.). É visível a quem estiver olhando a tela: ao contrário do overlay, a barra não troca respostas sensíveis por "Respondendo...".
- O texto digitado e o pedido só existem em memória e no stdin do processo `omasky bar request`; não vão a evento, log nem histórico.

### Limitações da barra

- Foco de teclado (`WlrKeyboardFocus.Exclusive` com `PanelWindow`), camadas reais no Hyprland e animações/transições não foram exercitados no Hyprland real; os testes cobrem a lógica pura (`BarModel.js`) e a leitura estática do QML/instalador, com `hyprctl` simulado.
- A barra depende do mesmo processo/instalação do overlay: se o overlay falhar ou estiver desligado, a barra também não funciona.
- O `install` não sobrescreve: atualizar exige mover/apagar a pasta de destino antes.
- Fora de `[overlay] enabled = true` não há como abrir a barra; em reunião/notas a barra limpa ouvido/passo/resposta/pendência e ignora esses eventos, e o `bar_send` é recusado com "barra só funciona no modo normal".

## Serviço systemd e pacote

Rascunhos da Fase 5c (não instalados nem testados com `makepkg`; nada é habilitado automaticamente):

- `packaging/systemd/omasky.service` — unidade de **usuário** (`systemd --user`), `Type=simple`, `ExecStart=%h/.cargo/bin/omasky start` (comentário no arquivo ensina a trocar por `/usr/bin/omasky` do pacote ou `%h/.local/bin/omasky`), `Restart=on-failure`, `RestartSec=2`, `After=`/`WantedBy=graphical-session.target`.
- `packaging/arch/PKGBUILD` — pacote `omasky` com fonte local (`source=()` vazio, sem git; compila a árvore do projeto com `cargo build --release --locked`). `depends`: `bubblewrap`, `quickshell`, `grim`, `slurp`, `tesseract`; `optdepends`: `superwhisper`, `edge-tts`, `tesseract-data-por`, `wtype`, `ydotool`, `tmux`, `wl-clipboard`, `kokoro-tts` (adaptador). Instala `/usr/bin/omasky`, `/usr/lib/systemd/user/omasky.service`, `quickshell/omasky.status`, `quickshell/omasky.settings` e `quickshell/omasky.overlay` em `/usr/share/omasky/` e `scripts/kokoro-tts` em `/usr/share/omasky/`. `config/*.example.toml` e `THIRD_PARTY.md` em `/usr/share/doc/omasky/` e a licença MIT em `/usr/share/licenses/omasky/LICENSE`.
- `packaging/omarchy/README.md` — passos manuais para instalar plugin e overlay a partir de `/usr/share/omasky/` e habilitar o serviço.

Instalar o serviço manualmente (unidade de usuário, não `sudo systemctl`):

```sh
mkdir -p ~/.config/systemd/user ~/.config/omasky ~/.local/share/omasky ~/.local/state
cp packaging/systemd/omasky.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now omasky.service
systemctl --user status omasky.service
journalctl --user -u omasky.service -f
```

Pelo pacote Arch, a unidade já fica em `/usr/lib/systemd/user/omasky.service`, mas continua desabilitada até você rodar `systemctl --user enable --now omasky.service`. Para usar outro binário sem editar o arquivo do sistema, crie um drop-in (`systemctl --user edit omasky.service`) e zere/defina `ExecStart=`.

Endurecimento incluído (compatível com o bubblewrap das tarefas e o Quickshell do overlay/barra): `LimitCORE=0`, `MemorySwapMax=0`, `NoNewPrivileges=yes`, `PrivateTmp=no`, `ProtectSystem=strict`, `ReadWritePaths=%h/.config/omasky %h/.local/share/omasky %t/omasky %h/.local/state` e `ProtectHome=read-only`.

- `PrivateTmp=no` é proposital: com `/tmp` privado o serviço não veria sockets/arquivos do `/tmp` real do usuário usados pelo Hyprland, pelo Quickshell e por binds; o `bwrap` já monta um tmpfs próprio em `/tmp` para cada tarefa.
- `ProtectHome=read-only` deixa a home somente leitura; `ReadWritePaths=` reabre a escrita em `~/.config/omasky`, `~/.local/share/omasky`, `%t/omasky` e `~/.local/state`, então as configurações e o socket em `%t/omasky` continuam funcionando.
- Os caminhos de `ReadWritePaths=` precisam existir antes de iniciar (o systemd não os cria; sem o prefixo `-`, a unidade falha se faltarem). Como `%t` é tmpfs, `%t/omasky` some ao sair da sessão: recrie-o após cada login ou use um drop-in com `-%t/omasky`.
- Ficaram **comentados com o motivo** no arquivo (podem quebrar `bwrap` ou `qs`): `RestrictNamespaces=` (o bwrap precisa de namespaces), `MemoryDenyWriteExecute=` (JIT do QML/Qt), `PrivateDevices=` (pode faltar `/dev/dri`), `SystemCallFilter=`/`~@mount` (unshare/mount/pivot_root do bwrap), `ProtectKernel*`/`ProtectControlGroups`/`ProtectHostname`/`ProtectClock` (sem teste real) e `PrivateNetwork=` (o daemon precisa de rede para Edge TTS e provedores).
- Limitações conhecidas: `/tmp` e `~/.cache` ficam somente leitura para o daemon/`qs`; binds `rw` de tarefas fora dos `ReadWritePaths=` herdam a montagem somente leitura da home e podem ficar sem escrita no sandbox.

Validação: `systemd-analyze --user verify packaging/systemd/omasky.service` só reclama que `%h/.cargo/bin/omasky` não existe neste ambiente (com um `ExecStart` existente, a verificação passa sem avisos); `bash -n packaging/arch/PKGBUILD` passa. Nada foi instalado, habilitado, compilado com `makepkg` nem testado com `bwrap`/Quickshell reais sob a unidade.
