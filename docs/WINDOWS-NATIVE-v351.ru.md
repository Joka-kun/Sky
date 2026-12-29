# Windows v351: исследовательский native агент с Linux OCI executor

Основа: `c4cbb58db03fa20c83d2fb923451ab41df5db4ea`, immutable original archive.
Старые исследования и технический v350 не изменяются.

Процесс Sky — Windows x86_64 MSVC `.exe`. Файловые операции, запечатывание
контракта, создание выбранной рабочей копии, model/tools loop, упаковка и
подготовка независимой review-копии выполняются нативно на Windows.
Проверки Python передаются единственному fixed helper и выполняются внутри
Linux OCI контейнера. Это не native Windows sandbox для произвольных программ.
`native_agent_execution=false` означает отсутствие Windows-native executor;
конкретный путь указан в `execution_backend`.

Root читает компоненты через NT handle-relative opens, отказывает reparse
points/junctions, DOS/ADS aliases и hardlinks, удерживает родителей от rename,
проверяет снимок до/после чтения. Новые private каталоги и mode0600/0400 имеют
protected owner-only DACL; readonly receipt дополнительно получает readonly
attribute. Исполняемые Unix modes не поддерживаются.

Замена файла разрешена только под новым study-root в каталогах `workspace` с
проверенной owner-only DACL. Это exclusive in-place rewrite: точный compare
снимка, flush, postverify, rollback при ошибке IO. Дескриптор не допускает
параллельного чтения/записи/rename; original source Apply всегда запрещён.
Аварийное завершение процесса может повредить только private workspace;
crash-atomic POSIX rename не заявляется.

Путь к helper в исходной сборке фиксирован. Пример размещения без данных оператора —
`C:\SkyStudy\v351\runtime\sky_oci_command.py`.
Fixed interpreter: установленный Python313 `python.exe`, флаги `-I -B`.
Модель не выбирает host executable, helper, Docker endpoint или конфигурацию.
JSON protocol и вывод ограничены; отмена передаётся marker в owned scratch;
helper обязан удалить собственный контейнер до успешного завершения.
Forced termination после grace даёт ошибку, без успешной квитанции.

AppContainer без создания профиля проверен отдельно и не принят: запуск
fixture exe и системного whoami завершился Windows error2, тогда как обычный
запуск fixture работал. Профили, реестр, глобальные ACL и политики не менялись.
Это независимый failed gate, который не заменяется обычным host shell.

Native delivery, source Apply, computer host, runtime init и OCI identity
custody не портированы. Полные исходные macOS tests не являются Windows suite.
Модельные вызовы и новая парная исследовательская приёмка требуют отдельных
квитанций; их нельзя выводить из компиляции или локальных fixture tests.
