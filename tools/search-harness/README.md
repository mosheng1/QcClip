# 搜索回归与性能测试

这个独立测试包直接编译 QcClip 的生产搜索模块，无需 GPUI、图形界面或 Windows SDK。测试使用临时数据库，不读取用户的剪贴板数据。

在项目根目录运行：

```powershell
cargo test --locked --manifest-path tools/search-harness/Cargo.toml --target-dir target/search-harness
cargo clippy --locked --manifest-path tools/search-harness/Cargo.toml --target-dir target/search-harness --all-targets -- -D warnings
```

显式运行十万条记录的性能测试：

```powershell
cargo test --locked --release --manifest-path tools/search-harness/Cargo.toml --target-dir target/search-harness benchmark_100k_records -- --ignored --nocapture
```

性能测试比较逐条原文扫描与索引筛选后精确匹配的计数，并断言结果一致。日志包含五次查询的中位耗时、候选数、构建时间和新增数据库体积。Windows 下输出的内存数据属于该测试程序，不能代表整个 QcClip 应用的内存占用。首次构建未完成、待更新或超出单条索引上限的记录会回退到原文匹配；常见的短查询也可能产生大量候选。

应用将 FTS5 派生索引保存在当前数据目录的 `qcclip.sqlite3` 内，索引不保存正文副本。后台索引任务是 QcClip 内的线程，不启动额外搜索进程。
