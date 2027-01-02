// 直接编译生产模块，提供不依赖 GPUI / Windows SDK 的搜索回归和性能验证。
#![cfg(test)]
#![allow(dead_code)]

#[path = "../../src/services/database/search.rs"]
mod search;
#[path = "../../src/services/database/search_index.rs"]
mod search_index;
