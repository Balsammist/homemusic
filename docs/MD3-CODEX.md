# MD3 Docs в Codex на ноутбуке

MD3 Docs MCP даёт Codex поиск по официальной документации Material Design 3 и возвращает точные ссылки на разделы. В HomeMusic я использую его, чтобы перед изменением GTK-интерфейса быстро найти рекомендации по компонентам, состояниям и анимациям. [Material Design 3](https://m3.material.io/)

## Подключить к Codex

Версия `3.0.0` с зависимостями уже лежит на ноутбуке в `~/codex/homemusic/tools/md3-docs-mcp`. Нужны Codex CLI, Node.js с поддержкой `NODE_USE_ENV_PROXY` (на ноутбуке Node 26) и локальный прокси `127.0.0.1:2080`.

Выполни в терминале один раз. Команда регистрирует MCP-сервер в пользовательских настройках Codex, поэтому он будет доступен и в других проектах.

```bash
codex mcp add md3-docs \
  --env HTTP_PROXY=http://127.0.0.1:2080 \
  --env HTTPS_PROXY=http://127.0.0.1:2080 \
  --env ALL_PROXY=http://127.0.0.1:2080 \
  --env NO_PROXY= \
  --env NODE_USE_ENV_PROXY=1 \
  --env MD3_WARMUP=0 \
  -- /usr/bin/env -u LD_PRELOAD /usr/bin/node "$HOME/codex/homemusic/tools/md3-docs-mcp/node_modules/md3-docs-mcp/dist/index.js"

codex mcp list
```

Перезапусти Codex и введи `/mcp` в терминальном интерфейсе. Должен появиться `md3-docs`. [Руководство Codex по MCP](https://developers.openai.com/codex/mcp/)

### Если зависимости нужно восстановить

В Bash выполни команды ниже. `npm ci` установит версии из `package-lock.json`. Кэш npm останется в `tools/.md3-npm-cache` рядом с комплектом.

```bash
cd "$HOME/codex/homemusic/tools/md3-docs-mcp"
env HTTP_PROXY=http://127.0.0.1:2080 HTTPS_PROXY=http://127.0.0.1:2080 \
    ALL_PROXY=http://127.0.0.1:2080 NO_PROXY= \
    npm ci --https-proxy http://127.0.0.1:2080 --cache "$PWD/../.md3-npm-cache" --no-audit --no-fund
```

Проверка напрямую с ноутбука, без запуска Codex:

```bash
cd "$HOME/codex/homemusic"
timeout 75s python3 tools/md3-docs-mcp/smoke.py
```

Скрипт должен вывести имена четырёх инструментов и строку `Official guideline read`. Если запрос падает, проверь прокси командой `curl --proxy http://127.0.0.1:2080 --max-time 10 -fsS -o /dev/null https://m3.material.io/`. [Документация пакета](https://www.npmjs.com/package/md3-docs-mcp/v/3.0.0)

## Как просить Codex

- «Через MD3 Docs найди рекомендации по focus и pressed для icon button. Примени их к кнопкам плеера в GTK и дай ссылки на разделы, которыми пользовался».
- «Проверь этот диалог по MD3. Сверь иерархию действий и отступы, затем отдельно проверь в GTK фокус с клавиатуры и закрытие по Esc».
- «Подбери по MD3 рекомендации для нижней панели плеера и её анимации. Учти reduced motion и существующую палитру HomeMusic».

`search_md3_docs` находит нужную тему, `read_md3_doc` читает конкретную страницу или подраздел, `get_md3_context` собирает несколько источников для реализации или ревью, а `browse_md3_docs` показывает каталог. Англоязычные термины вроде `icon button`, `state layer` и `motion` помогают искать по оригиналу.

## Что ещё ускоряет работу над HomeMusic

- Для задачи по интерфейсу дай скриншот текущего окна и коротко опиши нужное поведение при клике и с клавиатуры. Сверяй внешний вид с MD3, поведение с рабочим интерфейсом, а доступные возможности с API Hub и веб-клиентом.
- Проверь результат в реальном GTK-окне при 1920×1080 и запиши масштаб. На ноутбуке есть `native/verify_desktop.py`. Перед запуском проверь его требования и используй фикстуры для сценариев, которые могут менять медиатеку или очередь.
- Если работа идёт на двух машинах, передавай коммит или список затронутых файлов и конкретный результат проверки. Перед применением сверяй `git status --short`, чтобы сохранить локальные правки на ноутбуке.
