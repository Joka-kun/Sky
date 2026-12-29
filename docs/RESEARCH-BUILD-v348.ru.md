# Исследуемая сборка Sky v348

Здесь описана историческая сборка Sky для отдельного сравнения с
mini-SWE-agent на Luna и DeepSeek. Снимок v177 из большой серии остаётся
отдельным; его runtime и результаты этим коммитом не заменяются.

Из 86 Rust/Cargo файлов v177 изменён только `crates/sky/src/command.rs`: проверка
команд выполняется через общий OCI executor исследования. Модельный цикл,
протокол инструментов, выбор контекста и sealed contracts имеют исходные байты.
Полный список SHA256 находится в `RESEARCH-BUILD-v348.json`. Исторический
`SOURCE-PROVENANCE.json` продолжает описывать исходный импорт v177.

## Точная сборка

На исследовательском Mac использованы Cargo 1.99.0 и rustc 1.99.0, платформа
`aarch64-apple-darwin`. Каталог сборки должен находиться на SSD и быть отдельным
от действующего runtime:

```sh
cargo build --manifest-path crates/sky/Cargo.toml --release --locked --offline \
  --target-dir /path/on/ssd/sky-v348-build \
  --features study-batch-complete,study-denied-read-recovery,study-fused-verify,study-input-prefill,study-input-prefill-many,study-input-prefill-wide,study-prefill-references,study-source-prefill-core,study-stream-budget
```

В опубликованном снимке сохранены все девять features реально использованной
сборки. В исследовании `prefill_sources=false`, `prefill_references=false`,
`SKY_STUDY_PREFILL_CORE=1` не задан. Наличие features само по себе не означает
предзагрузку файлов. Оба агента сами читают одинаковые входные файлы.

SHA256 использованного бинарника:
`2e9e8978683747a09bb86039fb4ed5cac93ab6c71d9b83a5a2779a19d1ee7b77`.
Сборка в другом каталоге не обязана иметь тот же бинарный SHA256; равенство
исходников установлено отдельно по всем 86 файлам.

## OCI adapter и локальная привязка

В `research/v348-oci-support` опубликованы три вспомогательных скрипта с
обезличенными путями. В примере корневой каталог исследования расположен
в `/opt/sky/study`, профиль оператора хранится в `config/control-profile.json`
относительно этого каталога. В `RESEARCH-BUILD-v348.json` поле `captured_sha256`
описывает оригиналы, а `sha256` относится к опубликованным файлам.
Историческая сборка использовала фиксированные пути. Для нового размещения
требуется отдельная сборка и проверка.
Не подменяйте helper во время действующего прогона.

Helper использует существующую rootless Podman connection `sky-m3b` и image
`docker.io/library/python@sha256:26730869004e2b9c4b9ad09cab8625e81d256d1ce97e72df5520e806b1709f92`.
VM, операторский profile, fixtures, приватные graders, авторизация и модельные
запросы в Git не включены. `prepare.py` сохранён как импортируемая зависимость
helper; его main не следует запускать для восстановления готового прогона.
Источник mini-SWE-agent имеет commit
`04d809ceab9df28f9adaed044884180159172930` (upstream version 2.4.6), он не изменён.

Этот коммит устанавливает соответствие исходников исследуемой версии. Он не
объявляет завершённым сравнение, не публикует результаты и не заявляет
универсальную экономию или production acceptance.
