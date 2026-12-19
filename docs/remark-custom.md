# 备注功能：改动清单

给 Arke 加了「备注」列：给文件和文件夹写一句说明，显示在列表里，能排序、能分组。

上游出新版时，照这份清单逐项对一遍就知道要改哪里。

---

## 一、设计边界（先看这条）

**Arke 只负责读和显示，写备注靠外部程序 `FolderNote.exe`。**

- 右键「备注」→ 后台线程启动 `FolderNote.exe`，把选中的路径传给它
- 用户在那个程序里写完保存
- 它关闭后，Arke 给所有标题含 "Arke" 的窗口发一次 F5，备注列重新读盘

所以 Arke 里**没有写备注的代码**，也没有清除备注的代码。清除是在 FolderNote 里把文字删掉保存。

`FolderNote.exe` 的查找顺序：环境变量 `FOLDERNOTE_EXE` → 程序同目录的 `FolderNote.exe` → `FolderNote\FolderNote.exe` → `folder-note\FolderNote.exe`。

---

## 二、备注从哪读（优先级）

**文件夹**：`desktop.ini` 的 `InfoTip`，`[.ShellClassInfo]` 段优先。如果值看起来像编码串（纯 ASCII、含 `+`、以 `-` 结尾），判定为 Windows 的编码 InfoTip，改用兜底 JSON。

**文件**：依次尝试
1. NTFS 备用数据流 `\x05SummaryInformation` 里的 PIDSI_COMMENT（Windows「备注」属性写的地方）
2. 自己的 `FolderNoteComment` 流（UTF-8，去掉 NUL）
3. 兜底 JSON

**兜底 JSON**：`%LOCALAPPDATA%\FolderNote\note-history.json` 和 `file-notes.json`，按路径小写做键。先读 file-notes 再读 history（history 更新）。只在文件大小或修改时间变化时重读。

**一张表，后台读**：一个目录的备注由后台线程一次读完，存成一张表（名字 → 备注），画行时只在这张表里查。读之前先等列表静止 120 毫秒——目录在变（下载、编译、复制）时，逐次触发会把读盘连成一串。

表属于某一次目录加载（列表的 generation）：切目录、F5 重列才换表，做一次排序、文件夹大小回来、列表里多个文件，都**不会**让表作废或重读。读好之前查不到，所以**备注列第一次是空的，读好才出现**，大目录慢一些。

**新来的文件补读**：表里记着它读过哪些名字。目录里出现表上没有的名字（移动进来、解压出来、下载完成），只后台读这几个的备注再插进表，不用 F5。条目总数没变（删一个同时加一个）这一次不触发，下次再变会一起带上；超过 5 万条的目录不补读，只靠切目录和 F5。

**每路径 400 毫秒缓存**只剩给属性窗口用：它打开时问一次，不必为此读整个目录。

**排序、分组、导出都读同一张表**，不再各自读盘。

---

## 三、文件清单

### 新增

| 文件 | 行数 | 内容 |
|---|---|---|
| `crates/app/src/explorer/remark_ayu.rs` | 约 520 | 全部实现：读取、缓存、展示取值、调起 FolderNote、排序比较、分组标签 |

### 平台层（Windows 专属能力）

| 文件 | 内容 |
|---|---|
| `crates/platform/src/windows/streams.rs` | `read_ads(path, stream)`：用 `CreateFileW` 打开 `path:stream` 读原始字节（Rust 的 std 拒绝路径里的冒号，所以必须手写） |
| `crates/platform/src/windows.rs` | 一行 `mod streams;` |

---

## 四、登记点（搬不走，每个只改一两行）

上游更新后冲突几乎都出在这些地方。

| 文件 | 改了什么 |
|---|---|
| `crates/app/src/explorer.rs` | `pub(crate) mod remark_ayu;`；`Resort` 结构体加 `comments: Option<(Gen, u64, u64)>` |
| `crates/app/src/explorer/sort_filter.rs` | `SortExtras` 加 `comments` 字段；`SortRevs` 从 4 元组扩成 5 元组；`sort_entries` 开头转到备注排序；`sectioned_sort` 的 Comment 分支；`sorted` 里的 `needs_comments` 接线；`apply` 里写回版本号 |
| `crates/app/src/explorer/groups.rs` | `group_of` 和 `build` 各加一个 `comments` 参数（签名穿透，改不动）；Comment 分组标签调 `remark_ayu::group_label`；两处 `comment_map` 调用；6 处测试调用补 `None` |
| `crates/app/src/explorer/menu.rs` | `MenuCommand::Remark` 枚举项；图标合并到 `C::Properties \| C::Remark => Icon::Info` |
| `crates/app/src/explorer/menu/build.rs` | 一行：剪切/复制/重命名之后插入「备注」 |
| `crates/app/src/explorer/menu/commands.rs` | 一行：`C::Remark => self.open_remark_dialog(&targets, cx),` |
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
| `crates/app/locales/browse.yml` | `col.comment`、`group.no_comment`、`group.has_comment`（15 种语言） |
| `crates/app/locales/menus.yml` | `menu.remark`（15 种语言） |
| `crates/app/src/tests/source_checks.rs` | `SHARED_STATE` 登记 `explorer/remark_ayu.rs CACHE`、`STORE`、`prefs.rs SHOW_COMMENT`；`WINDOWS_ONLY` 加 `app/explorer/remark_ayu.rs` |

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

按上面「登记点」表反向删：先删各处那几行调用，再删 `remark_ayu.rs` 和模块声明，最后删语言包键。

不用动的：`crates/platform/src/windows/streams.rs`（`read_ads` 是通用能力，留着不碍事）。

---

## 八、已知欠账

- **没有写备注、没有清除备注**：全靠外部 `FolderNote.exe`
- **备注跟着路径走**：文件改名或移动后，兜底 JSON 按旧路径记的对不上（NTFS 备用数据流会跟着文件走，不受影响）
- **没有对账**：启动时不检查备注表里记录的文件是否还在
- **没有导出/导入**：备注散在三处，没有总表，也没法一键备份
- **菜单快照测试没跟上**：加了「备注」菜单项后，`context_menu`、`keyboard_reach`、`popup_menus` 等一批快照式测试需要更新期望值
- **备注列首次显示有延迟**：进目录后要等列表静止 120 毫秒才开始读，读完才显示。这是拿「不卡」换「先空一下」，和文件列表先出行、图标后补是同一个取舍
