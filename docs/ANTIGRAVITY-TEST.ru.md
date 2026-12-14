# Sky v5 с исполнителем Antigravity

Тестовая ветка `feature/agy-worker-preflight`. Сборка для проверки на macOS ARM64. В опубликованной 5.0.2 этих изменений нет. Номер пакета оставлен прежним, сборку различайте по `source_commit`.

Управляющий агент отправляет задание через `sky_delegate`. Sky готовит временную папку, один раз запускает штатный `agy` и после его завершения переносит разрешённые изменения в отдельную чистую копию. Только Sky запускает приёмочные проверки и выдаёт кандидата. Применение остаётся за управляющим.

## Подготовка

1. Установите штатный Antigravity CLI, войдите в нужную подписку внутри `agy`, проверьте доступ к выбранной модели. Для этого маршрута не нужен `sky-rs login --provider google`. Он относится к другому провайдеру.
2. В `agy` откройте `/settings` и отключите **Use AI Credits**. В файле `~/.gemini/antigravity-cli/settings.json` на верхнем уровне должно быть `"useG1Credits": false`. Отсутствие явного значения, нечитаемый файл или `true` блокируют запуск. Не заменяйте весь файл. [Как Google учитывает кредиты](https://antigravity.google/docs/cli/credits/).
3. Запускайте Sky вне внешнего `sandbox-exec`. Для команд, которым нужна песочница macOS, Sky сначала проверяет запуск и доступ к контрольному файлу. При отказе `sandbox_apply` получите `CHECK_BACKEND_FAILED` до обращения к исполнителю. Проверки, которые Sky выполняет встроенными средствами, не нуждаются в этом запуске.
4. Выберите отдельную учётную запись ОС и профиль `agy` без посторонних MCP-серверов, расширений, правил автозапуска и доступа к конфиденциальным материалам. Временная копия ограничивает переданные файлы и принимаемый патч. Сам процесс `agy` работает с правами пользователя. [Флаг `--sandbox` относится к терминалу](https://antigravity.google/docs/cli/modes/). Изоляция всех инструментов, дочерних агентов и браузера этим не гарантируется. Если тесты должны быть физически недоступны агенту, держите их на отдельной машине и проверяйте кандидата там.

### Из тестового архива

В распакованном каталоге проверьте сборку и при желании запустите автономный тест с имитатором `agy`. Ему нужен Python 3 и том с минимум 5 ГиБ свободного места для временной установки.

```sh
shasum -a 256 -c SHA256SUMS
./sky-rs --version
cat SOURCE_COMMIT
python3 -B antigravity_cli.py ./sky-rs
```

### Из исходников

В корне репозитория выполните команды ниже. Для работы из архива оставьте `DIST=./sky-rs`.

```sh
git switch feature/agy-worker-preflight
SKY_BUILD_COMMIT="$(git rev-parse HEAD)" cargo build --release --locked \
  --manifest-path crates/sky/Cargo.toml --features standalone-client --bin sky-rs
DIST=./crates/sky/target/release/sky-rs
python3 -B crates/sky/tests/antigravity_cli.py "$DIST"
```

## Отдельная установка

Выберите новый каталог на томе с минимум 5 ГиБ свободного места. Не меняйте рабочую установку и её регистрацию в MCP.

```sh
DIST="${DIST:-./sky-rs}"
BASE="$HOME/.sky-5-agy-test"
SKY="$BASE/bin/sky-rs"
"$DIST" install --prefix "$BASE"
"$SKY" setup --native-sandbox --provider antigravity \
  --agy-bin "$(command -v agy)" --model gemini-4-neon-medium
"$SKY" doctor
"$SKY" agent-config
```

При установке Sky сохраняет абсолютный путь и SHA-256 исполняемого файла. Если пропустить `--agy-bin`, Sky ищет `agy` в `PATH` во время настройки. После обновления CLI и ошибки `AGY_BINARY_CHANGED` проверьте новую версию и создайте отдельную установку. `doctor` проверяет настройки, хеш и условия запуска. Вход в аккаунт и доступность модели подтверждает только живое задание. Для `agy` флаг `doctor --check-model` не поддерживается.

## Выбор модели и уровня рассуждения

Выполните `agy models` в том же профиле. Доступность зависит от аккаунта и версии CLI. Используйте идентификатор из первой колонки. Sky передаёт его в `agy --model`, поэтому появление новой модели в каталоге не требует обновления списка внутри Sky.

| Модель | Примеры уровней из [каталога Google](https://antigravity.google/docs/cli/headless/) | Полный ID |
| --- | --- | --- |
| Gemini 4 Carbon | `low`, `medium`, `high` | `gemini-4-carbon-high` |
| Gemini 4 Neon | `low`, `medium`, `high`, `xhigh` | `gemini-4-neon-xhigh` |
| Gemini 4 Hydrogen | `low`, `medium`, `high`, `xhigh` | `gemini-4-hydrogen-low` |

Для `setup` и `run` записи `--model gemini-4-carbon-high` и `--model gemini-4-carbon --effort high` равнозначны. Флаг `--reasoning-effort` работает так же, как `--effort`. Явный уровень заменяет суффикс выбранной модели. Например, `run --effort low` при настройке Neon Medium выбирает `gemini-4-neon-low` только для этого задания. После завершения останется Neon Medium.

Указывайте уровень, для которого в `agy models` есть полный ID с таким суффиксом. [Уровень `max`](https://antigravity.google/docs/cli/commands/effort/) доступен только у части моделей. Для моделей с фиксированным бюджетом передавайте только точный ID. Sky не подбирает ближайший уровень при отказе. В старых тестовых установках с `model`, оканчивающимся на `-medium`, сохраняется Medium, даже если в конфиге было записано значение HTTP по умолчанию `high`.

## Пробное задание

Выполните из того же терминала. Этот шаг уже запускает настоящего агента и может расходовать квоту подписки.

```sh
PROJECT="$(mktemp -d)"
printf 'TODO\n' > "$PROJECT/answer.txt"
printf '%s\n' 'from pathlib import Path' 'assert Path("answer.txt").read_text().strip() == "OK"' > "$PROJECT/check.py"
"$SKY" run --project "$PROJECT" --scoped --write answer.txt \
  --task 'Replace TODO in answer.txt with OK.' \
  --check-input check.py --check 'python3 -I -B check.py'
cat "$PROJECT/answer.txt"
```

Ожидается `submitted=true`, `applied=false`, непустой `candidate` и исходный `TODO`. Для второго запуска можно передать `--model gemini-4-hydrogen-medium`.

## Подключение по MCP

Используйте `command` и `args` из `agent-config` под отдельным именем, например `sky-agy-test`. Добавляйте в конец `args` пару `"--allow-model"` и полный ID для каждого разрешённого варианта. Например, чтобы дать родительскому агенту выбор Carbon High и Neon XHigh, добавьте четыре элемента.

```text
"--allow-model", "gemini-4-carbon-high", "--allow-model", "gemini-4-neon-xhigh"
```

Без переопределения останется модель из `setup`. С разрешениями выше можно передать `"model": "gemini-4-carbon-high"`. Если в `setup` выбран Neon Medium, можно также передать одно поле `"reasoning_effort": "xhigh"` для Neon XHigh. Sky сначала вычисляет итоговый идентификатор, затем проверяет точное разрешение. Разрешение только на Neon Medium не даёт доступа к Neon XHigh.

Запустите отдельный MCP-процесс из окружения, в котором работает `doctor`. Держите stdin открытым до получения ответа.

Пример аргументов `sky_delegate` для того же проекта. Замените путь результатом `cd "$PROJECT" && pwd -P`. Повторно запрашивайте статус с тем же идентификатором, для новой попытки задавайте новый.

```json
{
  "project": "/absolute/path/to/test-project",
  "request_id": "agy-demo-001",
  "task": "Replace TODO in answer.txt with OK.",
  "write": ["answer.txt"],
  "check_inputs": ["check.py"],
  "checks": ["python3 -I -B check.py"],
  "model": "gemini-4-carbon-high"
}
```

Временная папка содержит `SKY-BRIEF.md` с задачей и правами, файлы `read` и исходники `write`. Входы `check_inputs` в неё не копируются. Список `create` задаёт допустимые новые файлы. Sky отклоняет изменения вне разрешённых путей, ссылки, удаление файлов и пустой патч. Поддерживаются текстовые замены UTF-8 в пределах лимитов Sky с суммарным размером новых текстов до 1 МиБ. Режимы `--apply`, `--stdio` и `--engine host` для этого исполнителя запрещены.

## Как читать результат

| Поле или ошибка | Что проверить |
| --- | --- |
| `external_agent.status` | `NOT_STARTED`, `FAILED` или `SUCCEEDED` относятся только к CLI. |
| `external_agent.reported_model` | Имя из `init.model` в [потоке событий CLI](https://antigravity.google/docs/cli/headless/). При несовпадении Sky отклоняет результат. Это не независимая проверка маршрутизации Google. |
| `external_agent.model_effort` | Уровень из суффикса ID, который вернул CLI. При отсутствии известного суффикса значение равно `null`. |
| `AGY_MODEL_UNAVAILABLE` | CLI отклонил выбор. Сверьте полный ID с `agy models`. |
| `AGY_MODEL_MISMATCH` | Агент сообщил другую модель. Sky отклонил результат. |
| `state`, `checks`, `candidate` | Принимайте только `SUCCEEDED` с прошедшими проверками и кандидатом. Успех CLI совместим с отказом Sky. |
| `external_agent.patch_sha256` | После проверки путей патч сохраняется в `$BASE/runs/<run_id>/AGENT-PATCH.json`. В нём полные новые тексты и хеши. Он остаётся и при провале тестов. Не публикуйте его с закрытым кодом. |
| `usage` | Данные терминального события `agy`. Неизвестный расход не равен нулю. Стоимость подписки и списание кредитов проверяются в аккаунте. |
| `AGY_QUOTA_EXHAUSTED` | Исчерпана квота. Sky не повторяет запрос и не переключает провайдера. |
| `AGY_CREDITS_NOT_DISABLED` | Проверьте настройку кредитов и HOME процесса, запускающего Sky. |
| `AGY_SCOPE_VIOLATION` | Проверьте списки разрешённых путей. Даже дополнительный скрытый файл в рабочей копии приводит к отказу. |

Для повторного теста на реальном проекте используйте отдельное задание на каждую модель и одинаковый исходный снимок. Сравните результаты Sky с независимыми закрытыми тестами. Сохраняйте статусы, число пройденных проверок, время и расход в аккаунте. Значения из имитатора CLI для оценки качества моделей и стоимости не подходят.
