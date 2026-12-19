mod progress;
pub(crate) use progress::PackageJob;
mod archive;
mod cloud;
mod snapshot;
pub(crate) use snapshot::copy_pages;
mod switch;
pub(crate) use switch::recover as recover_switch;

#[cfg(test)]
mod tests;

use super::{DataManagementError, DataManagementService};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) use cloud::CloudPackage;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("操作已取消")]
    Cancelled,
    #[error("{0}")]
    Message(String),
    #[error("数据包文件操作失败：{0}")]
    Io(#[from] std::io::Error),
    #[error("数据包数据库操作失败：{0}")]
    Sql(#[from] rusqlite::Error),
    #[error("数据包清单无效：{0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Data(#[from] DataManagementError),
    #[error("{0}")]
    Database(#[from] crate::services::database::DatabaseError),
    #[error("{0}")]
    Sync(#[from] crate::services::sync::Error),
}
pub(crate) type Result<T> = std::result::Result<T, Error>;
fn invalid<T>(message: &str) -> Result<T> {
    Err(Error::Message(message.into()))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scope {
    pub history: bool,
    pub favorites: bool,
    pub settings: bool,
    pub gallery: bool,
}
impl Scope {
    pub fn any(&self) -> bool {
        self.history || self.favorites || self.settings || self.gallery
    }
    pub fn contains(&self, other: &Self) -> bool {
        (!other.history || self.history)
            && (!other.favorites || self.favorites)
            && (!other.settings || self.settings)
            && (!other.gallery || self.gallery)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ExportOptions {
    pub scope: Scope,
    pub history_days: Option<u32>,
    pub favorite_tags: Vec<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub version: u32,
    pub created_at: i64,
    pub scope: Scope,
    pub history_count: u64,
    pub favorite_count: u64,
    pub filtered: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub full_backup: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImportMode {
    Merge,
    Replace,
}

pub(crate) struct PackagePreview {
    pub manifest: Manifest,
    pub local_data: bool,
    path: PathBuf,
    password: Option<zeroize::Zeroizing<String>>,
    stamp: (u64, std::time::SystemTime),
    legacy: Option<std::sync::Arc<PreparedPackage>>,
}

fn stamp(path: &Path) -> Result<(u64, std::time::SystemTime)> {
    let metadata = fs::metadata(path)?;
    Ok((metadata.len(), metadata.modified()?))
}

pub(crate) struct PreparedPackage {
    directory: tempfile::TempDir,
    pub manifest: Manifest,
}
impl PreparedPackage {
    pub fn root(&self) -> &Path {
        self.directory.path()
    }
}

impl DataManagementService {
    pub(crate) fn package_tags(&self) -> Result<Vec<(i64, String)>> {
        let connection = self.database.connect_read()?;
        let mut statement =
            connection.prepare("SELECT id, name FROM tags ORDER BY sort_order, id")?;
        Ok(statement
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn export_package(
        &self,
        job: &PackageJob,
        destination: &Path,
        options: &ExportOptions,
        password: Option<&str>,
    ) -> Result<()> {
        job.report("package.snapshot", 0, 0)?;
        if !options.scope.any() {
            return invalid("请选择要导出的数据");
        }
        if password.is_some_and(str::is_empty) {
            return invalid("加密密码不能为空");
        }
        if let Some(parent) = destination.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        if super::path_is_within_root(destination, &self.data_root)? {
            return invalid("导出文件不能保存在应用数据目录内");
        }
        let directory = tempfile::tempdir_in(&self.data_root)?;
        let manifest = crate::services::data_runtime::with_exclusive_operation(|| {
            snapshot::export(job, self, directory.path(), options)
        })?;
        archive::write(
            job,
            false,
            directory.path(),
            &manifest,
            destination,
            password,
        )
    }

    pub(crate) fn preview_package(
        &self,
        path: &Path,
        password: Option<&str>,
    ) -> Result<PackagePreview> {
        let stamp = stamp(path)?;
        let (manifest, legacy) = match archive::preview(path, password)? {
            Some(manifest) => (manifest, None),
            None => {
                let package = self.inspect_package(&PackageJob::default(), path, password)?;
                (package.manifest.clone(), Some(std::sync::Arc::new(package)))
            }
        };
        let local_data = self.database.connect_read()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM clipboard_history) OR EXISTS(SELECT 1 FROM favorites)",
            [],
            |r| r.get::<_, bool>(0),
        )? || self.data_root.join("config.json").try_exists()?
            || self.data_root.join("image_library").try_exists()?
            || self.data_root.join("sound").try_exists()?;
        Ok(PackagePreview {
            manifest,
            local_data,
            legacy,
            path: path.to_owned(),
            password: password.map(|p| zeroize::Zeroizing::new(p.to_owned())),
            stamp,
        })
    }

    pub(crate) fn prepare_package(
        &self,
        job: &PackageJob,
        preview: &PackagePreview,
        scope: &Scope,
    ) -> Result<std::sync::Arc<PreparedPackage>> {
        job.report("package.unpacking", 0, 0)?;
        let package = if let Some(legacy) = &preview.legacy {
            legacy.clone()
        } else {
            if stamp(&preview.path)? != preview.stamp {
                return invalid("数据包已变更，请重新选择");
            }
            let package = self.inspect_package(
                job,
                &preview.path,
                preview.password.as_ref().map(|p| p.as_str()),
            )?;
            if package.manifest != preview.manifest || stamp(&preview.path)? != preview.stamp {
                return invalid("数据包已变更，请重新选择");
            }
            std::sync::Arc::new(package)
        };
        if (scope.history || scope.favorites)
            && super::upgrade::status(package.root()).map_err(|e| Error::Message(e.to_string()))?
                == super::upgrade::Status::Resume
        {
            super::upgrade::optimize(package.root(), |_, done, total| {
                job.report("package.optimizing", done, total).is_ok()
            })
            .map_err(|e| Error::Message(format!("升级旧版数据包失败：{e}")))?;
        }
        Ok(package)
    }

    pub(crate) fn inspect_package(
        &self,
        job: &PackageJob,
        path: &Path,
        password: Option<&str>,
    ) -> Result<PreparedPackage> {
        let directory = tempfile::tempdir()?;
        let manifest = archive::read(job, path, directory.path(), password)?;
        snapshot::validate(job, directory.path(), &manifest)?;
        Ok(PreparedPackage {
            directory,
            manifest,
        })
    }

    pub(crate) fn package_is_encrypted(path: &Path) -> Result<bool> {
        archive::is_encrypted(path)
    }

    // 调用方已持有独占数据锁，快照和后续写入之间不得有其他写入。
    pub(crate) fn backup_current(&self, job: &PackageJob, backup: &Path) -> Result<()> {
        let current = tempfile::tempdir_in(&self.data_root)?;
        job.report("package.backing_up", 0, 0)?;
        snapshot::copy_current(job, self, current.path())?;
        if let Some(parent) = backup.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut manifest = snapshot::manifest(
            current.path(),
            Scope {
                history: true,
                favorites: true,
                settings: true,
                gallery: true,
            },
            false,
        )?;
        manifest.full_backup = true;
        archive::write(job, true, current.path(), &manifest, backup, None)
    }

    pub(crate) fn import_package(
        &self,
        job: &PackageJob,
        package: &PreparedPackage,
        scope: &Scope,
        mode: ImportMode,
        keep_backup: bool,
    ) -> Result<(
        Option<PathBuf>,
        crate::services::data_runtime::DataSwitchGuard,
    )> {
        if !scope.any() || !package.manifest.scope.contains(scope) {
            return invalid("请选择数据包中包含的数据范围");
        }
        job.check()?;
        // 从备份到应用期间保持独占，避免覆盖用户在预览之后的新操作。
        let (result, guard) =
            crate::services::data_runtime::with_exclusive_operation_and_guard(|| {
                let marker = self
                    .data_root
                    .join(super::IMPORT_DIRECTORY)
                    .join(super::IMPORT_MARKER);
                if fs::symlink_metadata(&marker).is_ok() {
                    super::preserve_failed_import(&self.data_root)?;
                }
                recover_switch(&self.data_root)?;
                let backup = if keep_backup {
                    let backup = self.data_root.join(".package-backups").join(format!(
                        "before-import-{}.qcclip-data",
                        uuid::Uuid::new_v4()
                    ));
                    self.backup_current(job, &backup)?;
                    Some(backup)
                } else {
                    None
                };
                snapshot::merge(
                    job,
                    self,
                    package.root(),
                    scope,
                    mode,
                    package.manifest.full_backup,
                )?;
                Ok::<_, Error>(backup)
            });
        Ok((result?, guard))
    }
}
