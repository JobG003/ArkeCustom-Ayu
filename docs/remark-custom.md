# 备注功能：改动清单

给 Arke 加了「备注」列：给文件和文件夹写一句说明，显示在列表里，能排序、能分组。

## 模块边界（更新上游时先看这条）

**咱们的定制代码都收在 `crates/app/src/explorer/remark_ayu/` 一个模块里：`mod.rs` 是核心，`editor.rs` 是编辑框。上游只看到最小的调用，以后上游更新优先只调这些调用，实在需要改接线时，再按下面「登记点」表改对应一行。**

上游升级的适配原则：
1. 先只动 `remark_ayu/mod.rs` 和 `remark_ayu/editor.rs` 里的逻辑，不把定制逻辑写进上游共享文件。
2. 上游共享文件里只留一行调用或一行注册，能挪回备注模块的就挪回去。
3. 必须改的接线（列枚举、设置字段、语言键、菜单、确认框、排序、渲染）集中在「登记点」表里，每次更新先对照这张表。

上游出新版时，照这份清单逐项对一遍就知道要改哪里。

---

## 一、设计边界（先看这条）

**写备注在 Arke 自己画的对话框里做（`explorer/remark_ayu/editor.rs`），不再调用外部程序；单条清除和 CSV 批量导入也都在 Arke 里，写之前先备份。**

- 右键「备注」→ 弹 Arke 自己的对话框（`Dialog` + `TextInput`，深浅色主题跟着主界面）：上面一行单条显示路径、多选显示「已选择 N 个项目」，中间是多行输入框，底部「清除备注 / 取消 / 保存」（没有备注时不显示清除按钮）
- 打开时输入框里是当前备注（取自内存里的备注表，不读盘）；多选只在当前目录内存表里查，全部选中项备注相同才预填，不逐项读盘；Enter 保存、Esc 关闭、点遮罩也关闭
- 单条保存写入走 `remark_ayu/mod.rs` 的 `save_comment`：文件夹写 `desktop.ini` 的 `InfoTip`；文件写 `SummaryInformation` PID 6，属性系统不支持时退回 `file-notes.json`；多选保存由后台线程逐项写入同一段备注，写完只把变更路径发回当前窗口（`AppEvent::RemarksChanged`），不再给所有可见窗口发 F5
- 输入框清空后点保存、或点「清除备注」，都先进入确认框（单选确认单个、多选确认全部）；确认后走后台备份清除流程，未确认不改文件
- 单条/多选保存成功后只更新当前目录备注表里对应的路径（`remarks_changed`）；若表还在分批读取则整表重读。其他 Arke 窗口在下次打开目录或刷新时读取最新备注，不再被 F5 强制重列
- 原来调外部 `FolderNote.exe` 的路径（含 `FOLDERNOTE_EXE` 查找）已删除
- 右键「清除备注…」→ 弹出确认框 → 确认后在后台线程执行：
  1. 先把每个待清项目的原值写进备份 JSON
  2. 备份完整落盘成功后才开始清
  3. 文件只通过 Windows 属性系统清 `SummaryInformation` 的 PID 6（备注），其他属性保留；同时移除自己的 `FolderNoteComment` 流
  4. 文件夹只移除 `desktop.ini` 里的 `InfoTip` 行，其他键、其他段保留；如果删完没有内容就删掉 `desktop.ini`
  5. 两份兜底 JSON（`file-notes.json`、`note-history.json`）同步删掉对应路径
  6. 有项目被清掉时，只把变更路径发回当前窗口做局部更新（`AppEvent::RemarksChanged`），不再给所有窗口发 F5

清除前的备份放在 `%APPDATA%\Arke\remark-backups\remark-clear-年月日-时分秒-毫秒.json`，每条记录含：路径、类型（file/folder）、原备注、来源（`desktop.ini` / `SummaryInformation` / `FolderNoteComment` / `file-notes.json` / `note-history.json`）、UTC 时间。备份写入失败时一条备注都不清；某条清理失败会在提示里报已清多少、失败多少，并给出备份路径。备份目录只保留最近 50 份（清除和导入合计）：每次备份落盘成功后，在同一个后台操作线程里顺手删掉更旧的 `remark-clear-*.json` / `remark-import-*.json`，删除失败只记日志，不影响本次备份；不轮询、不常驻、不占内存。清除、导出、导入成功提示里带文件路径时，提示条会多出「打开文件位置」按钮，点击后在当前 Arke 窗口跳到所在文件夹并选中这个文件（备份 JSON、导出的 CSV 都一样）。

批量导入也走同样原则：空白处右键「导入备注表…」→ 系统文件选择框选 CSV → 后台解析并与磁盘对账 → 弹窗显示新增/修改/不变/缺失条数 → 点「仅补写空缺」或「覆盖导入」→ 后台先写备份 `remark-backups\remark-import-时间.json`（动手前重新读一遍当前原值）→ 备份成功后写回 → 回读验证 → 只把写入路径发回当前窗口做局部更新。导入前提示条数不通过就不写。

`remark_ayu/mod.rs` 不在树里时（`build.rs` 的 `has_remark_ayu` 关掉），备注编辑框变成一个提示「这个版本没有备注功能」的占位，什么也不画。

---

## 二、备注从哪读（优先级）

**文件夹**：`desktop.ini` 的 `InfoTip`，`[.ShellClassInfo]` 段优先。如果值看起来像编码串（纯 ASCII、含 `+`、以 `-` 结尾），判定为 Windows 的编码 InfoTip，改用兜底 JSON。

**文件**：依次尝试
1. NTFS 备用数据流 `\x05SummaryInformation` 里的 PIDSI_COMMENT（Windows「备注」属性写的地方）
2. 自己的 `FolderNoteComment` 流（UTF-8，去掉 NUL）
3. 兜底 JSON

**兜底 JSON**：`%LOCALAPPDATA%\FolderNote\note-history.json` 和 `file-notes.json`，按路径小写做键。先读 file-notes 再读 history（history 更新）。只在文件大小或修改时间变化时重读。

**一张表，后台读**：一个目录的备注由后台线程读取，先读当前屏幕可见行和下面几行，马上显示；剩余条目分小批（256 条）后台补齐，最后才把表标记为完整。画行时只在这张表里查。读之前先等列表静止 120 毫秒——目录在变（下载、编译、复制）时，逐次触发会把读盘连成一串。

表属于某一次目录加载（列表的 generation）：切目录、F5 重列才换表，做一次排序、文件夹大小回来、列表里多个文件，都**不会**让表作废或重读。表未读完整前，排序、分组、按备注筛选先等全表完成，避免行来回跳。

**新来的文件补读**：表里记着它读过哪些名字，并记住上次核对时的列表版本（`model.version`）。目录里出现表上没有的名字（移动进来、解压出来、下载完成），只后台读这几个的备注再插进表，不用 F5；条目总数没变但名字变了（改名、替换）也会按版本变化发现并补读；已移走的旧名字同步从表里清掉。超过 5 万条的目录不补读，只靠切目录和 F5。

**每路径 400 毫秒缓存**只剩给属性窗口用：它打开时问一次，不必为此读整个目录。

**排序、分组只读同一张表**，不再各自读盘。

**导出备注总表（CSV）**：文件列表空白处右键「导出备注总表」。命令在后台线程运行，只读不改任何备注：读取 `file-notes.json` 和 `note-history.json` 两份全量记录（history 覆盖 file-notes），再用当前目录内存里的备注表覆盖同路径（这样不走 FolderNote 的原生备注也能进表），按路径小写去重、排序。文件自动写到侧栏「下载」目录（没有就退到用户目录），文件名 `备注总表 YYYY-MM-DD.csv`（重名自动加 ` (2)`）；写法是先写 `.csv.ayu.tmp` 再原子替换，成功后提示条数和完整路径。

CSV 固定为 UTF-8 BOM、CRLF 行尾，表头固定 `路径,备注`（不随语言变化，导入也按这个格式认）。路径和备注含逗号、双引号、换行或首尾空白时按 RFC 4180 用双引号包住，内部双引号写成两个。导出范围不扫全盘：外部程序直接写、但既不在 FolderNote 记录里、也不在当前目录的备注不会出现在表里。

**导入备注表（第 6 项）**：只收 UTF-8 CSV，表头按名字找 `路径`、`备注` 两列，后面允许继续加列（多余的列忽略）。空行、空路径、空备注的行跳过；同一路径重复时后面的覆盖前面的。对账时按完整路径查磁盘：不存在算「缺失」，没有原备注算「新增」，原备注相同算「不变」，不同算「修改」。导入时：
- **覆盖导入**：写入新增和修改的条目（不变的跳过）。
- **仅补写空缺**：只写原来没有备注的条目，已有备注的不动。
- 缺失路径不写，只在结果里报数量。
- 写入前先把所有目标路径上现有的非空备注重新读一遍并备份到 `remark-import-时间.json`；备份失败整批不写。
- 文件夹写 `desktop.ini` 的 `InfoTip`（保留其他键/段，UTF-16LE BOM、隐藏+系统）；文件先通过 Windows 属性系统写 `SummaryInformation` PID 6（保留其他属性）并清掉旧 `FolderNoteComment` 流；属性系统不支持时退回 `file-notes.json`。
- `note-history.json` 记录所有写入成功的路径；`file-notes.json` 对原生写入成功的文件删键、对退回 JSON 的文件写入。
- 每个写过的条目再回读一遍，读到的备注必须等于表里的文本才算成功；写入失败或回读不符计入失败条数。完成后只把写入路径发回当前窗口做局部更新。
- 导入里的空备注行不会用来清空备注；要清空请走右键「清除备注…」。

---

## 三、文件清单

### 新增

| 文件 | 行数 | 内容 |
|---|---|---|
| `crates/app/src/explorer/remark_ayu/mod.rs` | 约 2600 | 全部实现：读取、后台可见行优先的备注表、分批补齐与查看表版本后的新文件/改名补读、每路径缓存、展示取值、调起 FolderNote、排序比较、分组标签、只看有/无备注的纯内存过滤、保存/清除/导入后的局部更新（`remarks_changed`）、确认后清除备注（备份、清 `desktop.ini` InfoTip / PID 6 / 备用流 / 两份 JSON、回读验证）、导出备注总表 CSV（合并两份记录与当前目录内存表、UTF-8 BOM、转义、原子写文件）、导入备注表（文件选择、RFC 4180 解析、对账计数、覆盖/补写、自动备份、写回 desktop.ini / PID 6 / 备用流 / 两份 JSON、回读验证） |
| `crates/app/src/explorer/remark_ayu_off.rs` | 约 190 | 接口占位：`remark_ayu/mod.rs` 被删掉时由 `build.rs` 自动切换过来，所有备注为空、过滤按钮不显示（`filter_available()` 返回 false）、清除/导出/导入提示功能未启用 |
| `crates/app/src/explorer/remark_ayu/editor.rs` | 约 440 | 备注编辑框：`RemarkEditor` 状态（同时只有一个）、`open_remark_dialog`、多选预填 `initial_remark_for_targets`、`save_remark`、清除确认、`close_remark_dialog`、`render_remark_editor`；用共享 `Dialog` + `TextInput` 画，支持单选和多选批量编辑，Enter 保存 / Esc 关闭 / 点遮罩关闭；没有 `remark_ayu/mod.rs` 时整块退化成占位（`#[cfg(not(has_remark_ayu))]`） |

### 平台层（Windows 专属能力）

| 文件 | 内容 |
|---|---|
| `crates/platform/src/windows/streams.rs` | `read_ads` / `remove_ads`：读写删 `path:stream`；`set_summary_comment` / `clear_summary_comment`：经 `IPropertyStore` 写/清 PID 6 并提交，保留其他属性；`make_writable` / `set_hidden_system`：处理 `desktop.ini` 的只读、隐藏、系统属性 |
| `crates/platform/src/windows.rs` | 一行 `mod streams;` |

---

## 四、登记点（搬不走，每个只改一两行）

上游更新后冲突几乎都出在这些地方。

| 文件 | 改了什么 |
|---|---|
| `crates/app/build.rs` | 看 `src/explorer/remark_ayu/mod.rs` 是否存在：存在就设置 `cfg(has_remark_ayu)`，不存在就不编译备注实现，接入点自动走 `remark_ayu_off.rs` 占位 |
| `crates/app/src/explorer.rs` | 模块声明按开关二选一：有文件时 `mod remark_ayu;`，没有文件时 `mod remark_ayu_off; use remark_ayu_off as remark_ayu;`；`Resort` 结构体加 `comments: Option<(Gen, u64, u64)>`；`AppEvent::RemarksChanged { paths }` 用于保存/清除/导入后的当前窗口局部更新 |
| `crates/app/src/explorer/sort_filter.rs` | `SortExtras` 加 `comments` 字段；`SortRevs` 从 4 元组扩成 5 元组；`sort_entries` 开头转到备注排序；`sectioned_sort` 的 Comment 分支；`sorted` 里的 `needs_comments` 接线；`apply` 里写回版本号；`view()` 末尾经 `remark_filtered` 做纯内存过滤 |
| `crates/app/src/explorer/filters.rs` | 筛选面板加「有备注 / 无备注」两个备注滤片（调 `remark_choice`）；`any_filter` 计入备注过滤；`clear_filters` 清掉备注过滤 |
| `crates/app/src/explorer/scope.rs` | `PanelItem::Remark(RemarkFilter)`；`panel_rows` 登记两个备注滤片位置；回车/点击切换；`panel_at` 加 Remark 回退 |
| `crates/app/src/explorer/view/list.rs` | 备注过滤下结果为空时同样显示无匹配提示（条件加 `remark_filter_active()`） |
| `crates/app/src/tests/search.rs` | `panel_name` 增加 `PanelItem::Remark` 的读屏名称 |
| `crates/app/src/explorer/groups.rs` | `group_of` 和 `build` 各加一个 `comments` 参数（签名穿透，改不动）；Comment 分组标签调 `remark_ayu::group_label`；两处 `comment_map` 调用；6 处测试调用补 `None` |
| `crates/app/src/explorer/menu.rs` | `MenuCommand::Remark`、`MenuCommand::ClearRemark`、`MenuCommand::ExportRemarks`、`MenuCommand::ImportRemarks` 枚举项；图标 `C::Remark \| C::ExportRemarks \| C::ImportRemarks => Icon::Remark`、`C::ClearRemark => Icon::Trash` |
| `crates/app/src/explorer/menu/build.rs` | 剪切/复制/重命名之后插入「备注」（图标按钮行）；属性下方插入「清除备注…」文本行；背景菜单属性下方插入「导出备注总表」「导入备注表…」 |
| `crates/app/src/explorer/menu/commands.rs` | 四行：`C::Remark`、`C::ClearRemark`、`C::ExportRemarks`、`C::ImportRemarks => self.choose_remark_import(window, cx)` |
| `crates/app/src/explorer.rs`（编辑框） | 两行：字段 `remark_editor: remark_ayu::RemarkEditor`、初始化 `Default::default()`（模块声明由 `remark_ayu` 统一提供） |
| `crates/app/src/explorer/view.rs`（编辑框） | `render_floating` 里加一行 `self.render_remark_editor(window, cx),`，和确认框、冲突框并列 |
| `crates/app/locales/menus.yml`（编辑框） | `menu.remark_save`、`menu.remark_hint`（15 种语言） |
| `crates/app/src/explorer/confirm.rs` | `ConfirmAction::ClearRemarks { targets }`、`ConfirmAction::ImportRemarks { preview }`；`Confirm.between` 与 `ask_with_between` 让导入框有第三个按钮「仅补写空缺」；`confirm_between` / `confirm_ok` 分别走补写/覆盖；`render_questions` 调 `poll_remark_import` |
| `crates/app/src/explorer/view.rs` | `before_render` 调 `poll_remark_import(window, cx)`，后台解析完的预览在下一帧弹对话框 |
| `crates/platform/src/windows/streams.rs` | 新增 `remove_ads`、`set_summary_comment`、`clear_summary_comment`、`make_writable`、`set_hidden_system` 和对应测试 |
| `crates/app/src/explorer/details.rs` | 两处 `Col::Comment => ...` 渲染 |
| `crates/app/src/explorer/view/list.rs` | 一处 `Col::Comment => ...` |
| `crates/app/src/explorer/sortopts.rs` | 列名、宽度基准、是否可移动（约 4 处） |
| `crates/app/src/properties/facts.rs` | 属性窗口：备注非空才显示一行 |
| `crates/app/src/prefs.rs` | `Col::Comment` 枚举项；`MOVABLE` 数组变成 10 项；`SHOW_COMMENT` 静态；显示/顺序/标签/宽度各一处 |
| `crates/app/src/settings.rs` | `show_comment: bool`（默认 **true**）；`column_widths.comment` |
| `crates/app/src/settings/read.rs` | 字段白名单加 `show_comment` |
| `crates/core/src/sort.rs` | `SortColumn::Comment`：枚举项、key、显示名、比较返回 `Ordering::Equal`（真正的比较在 app 层做） |
| `crates/platform/src/windows/viewsite.rs` | `SortColumn::Comment` 映射到 `PKEY_Size`（Windows 没有对应列，只能借一个） |
| `crates/ui/src/theme.rs` | `col_comment` 宽度 180.0 |
| `crates/app/locales/browse.yml` | `col.comment`、`group.no_comment`、`group.has_comment`、`filter.has_remark`、`filter.no_remark`（15 种语言） |
| `crates/app/locales/menus.yml` | `menu.remark`、`menu.clear_remark`、`menu.export_remarks`、`menu.import_remarks`（15 种语言） |
| `crates/app/locales/operations.yml` | `confirm.clear_remark_title/one/many/ok`、`remark.cleared/none_cleared/clear_partial/clear_failed/selected_many/saved_many/save_partial`、`remark.export_stem/export_stem_dated/exported/export_failed/export_no_folder`、`remark.import_pick_title/import_filter/import_title/import_body/import_fill/import_overwrite/imported/import_partial/import_failed`（15 种语言） |
| `crates/app/src/tests/source_checks.rs` | `SHARED_STATE` 登记 `explorer/remark_ayu/mod.rs CACHE`、`STORE`、`prefs.rs SHOW_COMMENT`；`WINDOWS_ONLY` 加 `app/explorer/remark_ayu/mod.rs` |

---

## 五、排序和分组的规则

**排序**（`SortColumn::Comment`）：
- 没有备注的**永远排最后**，升序降序都一样
- 然后按文字大小写不敏感比较
- 再按名字兜底
- 文件夹块按原有规则（`mixed` / `folders_join` / `always_first`）

**分组**：只有两个组——「有备注」「无备注」。

---

## 六、上游出新版时按这个顺序做

1. `git fetch upstream`，把新版源码快照提交打 tag
2. 对着上面「登记点」表逐个文件看冲突，冲突基本都是同一行被上游改了
3. `cargo check -p arke-app` 先过编译
4. `cargo clippy -p arke-app --all-targets` 过规范（项目会拦 `unsafe` 缺安全注释、`std::sync::Mutex`、硬编码界面文字）
5. `cargo test -p arke-app source_checks` 过架构检查（分层、全局状态登记、界面文字走语言包）
6. 跑 `cargo build --release`，用 `target\release\Arke.exe` 覆盖到安装目录实测

---

## 七、想整个关掉这个功能

把 `crates/app/src/explorer/remark_ayu/mod.rs` 整个删掉即可（或者改名移走）：`build.rs` 发现文件不在，就不设置 `cfg(has_remark_ayu)`，`explorer.rs` 自动改用 `remark_ayu_off.rs` 的空接口，项目照常编译。

此时备注列仍登记在列里但显示为空，右键「备注」「清除备注…」「导出备注总表」「导入备注表…」会提示功能未启用，按备注分组只剩「无备注」，排序回到普通名字顺序；不读备注、不启动 FolderNote、不清用户数据、不导出也不导入文件。想连列、菜单、语言键也清掉，再按上面「登记点」表反向删即可。

不用动的：`crates/platform/src/windows/streams.rs`（`read_ads` / `remove_ads` / `set_summary_comment` / `clear_summary_comment` 都是通用能力，留着不碍事）。

---

## 八、已知欠账

- **备份还没做一键恢复界面**：清除/导入都先备份到 `%APPDATA%\Arke\remark-backups`，恢复要按备份 JSON 手工写回（CSV 可走导入）
- **清除可能被只读文件或权限挡住**：会保留备份并提示成功/失败条数，不自动改文件权限
- **备注跟着路径走**：文件改名或移动后，兜底 JSON 按旧路径记的对不上（NTFS 备用数据流会跟着文件走，不受影响）
- **没有对账**：启动时不检查备注表里记录的文件是否还在
- **导入只收 UTF-8 CSV，且空备注行会被跳过**：空备注不会用来清空原备注；要清空走右键「清除备注…」。表头后面新增的列可以保留，当前忽略
- **导入失败不会自动回滚已写条目**：备份里有导入前原值；写入或回读失败的条目计入失败数并提示备份路径
- **导出范围不是全盘扫描**：覆盖 FolderNote 两份记录和当前目录内存表；外部程序直接写、又不在记录里也不在当前目录的备注不会自动进表
- **菜单快照测试没跟上**：加了「备注」菜单项后，`context_menu`、`keyboard_reach`、`popup_menus` 等一批快照式测试需要更新期望值
- **备注列首次显示有延迟**：进目录后要等列表静止 120 毫秒才开始读；屏幕可见行先显示，整个目录依次补齐。排序、分组、按备注筛选要等全表完成
