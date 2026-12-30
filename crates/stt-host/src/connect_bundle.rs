//! 启动联机助手前按需准备组件. 联机关闭时不访问压缩数据.
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use flate2::bufread::DeflateDecoder;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

struct Component {
    name: &'static str,
    size: u64,
    hash: [u8; 32],
    data: &'static [u8],
}

const BUNDLE: &[Component] = include!(concat!(env!("OUT_DIR"), "/connect_bundle.rs"));

// 不跟随组件目录中的链接或联接点, 尤其是稍后可能请求 UAC 的助手.
fn check_path(path: &Path, directory: bool) -> io::Result<()> {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    match path.symlink_metadata() {
        Ok(meta) if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
            Err(io::Error::other("联机组件路径不能是链接或联接点"))
        }
        Ok(meta) if meta.is_dir() != directory => Err(io::Error::other("联机组件路径类型错误")),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

impl Component {
    fn matches(&self, file: &mut File) -> io::Result<bool> {
        if file.metadata()?.len() != self.size {
            return Ok(false);
        }
        let mut hash = Sha256::new();
        io::copy(file, &mut hash)?;
        Ok(<[u8; 32]>::from(hash.finalize()) == self.hash)
    }

    fn verified(&self, path: &Path) -> io::Result<Option<File>> {
        check_path(path, false)?;
        // 仅共享读权限, 将校验过的文件保持打开直到助手退出.
        let mut file = match File::options().read(true).share_mode(1).open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(self.matches(&mut file)?.then_some(file))
    }

    fn ensure(&self, dir: &Path) -> io::Result<File> {
        let path = dir.join(self.name);
        if let Some(file) = self.verified(&path)? {
            return Ok(file);
        }

        // 同目录流式写入, 校验通过再原子替换. 解压失败时保留旧文件.
        let mut temp = NamedTempFile::new_in(dir)?;
        let mut decoder = DeflateDecoder::new(self.data).take(self.size + 1);
        io::copy(&mut decoder, &mut temp)?;
        temp.rewind()?;
        if !self.matches(temp.as_file_mut())? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "内嵌组件校验失败",
            ));
        }
        drop(temp.persist(&path).map_err(|e| e.error)?);
        self.verified(&path)?
            .ok_or_else(|| io::Error::other("联机组件写入后校验失败"))
    }
}

pub(super) fn prepare(helper: &Path) -> Result<Vec<File>, String> {
    if BUNDLE.is_empty() {
        return Ok(Vec::new());
    }
    if helper.file_name() != Some(stt_steamclient::CONNECT_HELPER_FILE_NAME.as_ref()) {
        return Err("联机助手文件名与内嵌组件不匹配".into());
    }
    let dir = helper.parent().ok_or("未配置联机目录")?;
    let parent = dir.parent().ok_or("未配置数据目录")?;
    check_path(parent, true)
        .and_then(|()| check_path(dir, true))
        .and_then(|()| fs::create_dir_all(dir))
        .map_err(|e| format!("无法准备 steamtools/connect 目录: {e}"))?;
    BUNDLE
        .iter()
        .map(|item| {
            item.ensure(dir)
                .map_err(|e| format!("无法准备联机组件 {}: {e}", item.name))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample() -> Component {
        Component {
            name: "sample.bin",
            size: 3,
            hash: Sha256::digest(b"abc").into(),
            // 存储 abc 的单个 DEFLATE 原样块.
            data: b"\x01\x03\x00\xfc\xffabc",
        }
    }

    #[test]
    fn correct_file_skips_decoder_and_cannot_be_replaced_during_session() {
        let dir = tempdir().unwrap();
        let mut item = sample();
        let path = dir.path().join(item.name);
        let guard = item.ensure(dir.path()).unwrap();
        assert!(fs::write(&path, b"xyz").is_err());
        item.data = b"";
        item.ensure(dir.path()).unwrap();
        drop(guard);
        assert_eq!(fs::read(path).unwrap(), b"abc");
    }

    #[test]
    fn replaces_outdated_and_same_size_corrupt_files() {
        let dir = tempdir().unwrap();
        let item = sample();
        let path = dir.path().join(item.name);
        for old in ["older", "xyz"] {
            fs::write(&path, old).unwrap();
            item.ensure(dir.path()).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"abc");
        }
    }

    #[test]
    fn failed_repair_keeps_previous_file_and_cleans_temporary_files() {
        let dir = tempdir().unwrap();
        let mut item = sample();
        let path = dir.path().join(item.name);
        fs::write(&path, "old").unwrap();
        let lock = File::options()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        assert!(item.ensure(dir.path()).is_err());
        drop(lock);
        item.hash = [0; 32];
        assert!(item.ensure(dir.path()).is_err());
        item.data = &[];
        assert!(item.ensure(dir.path()).is_err());
        assert_eq!(fs::read(path).unwrap(), b"old");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn component_does_not_replace_a_directory() {
        let dir = tempdir().unwrap();
        let item = sample();
        let path = dir.path().join(item.name);
        fs::create_dir(&path).unwrap();
        assert!(item.ensure(dir.path()).is_err());
        assert!(path.is_dir());
    }

    // 发布脚本先构建 DLL 再运行测试, 用自更新实际采用的限制检查产物.
    #[cfg(not(debug_assertions))]
    #[test]
    fn release_dlls_pass_updater_checks() {
        for spec in &stt_update::COMPONENTS {
            let bytes = fs::read(Path::new("../../target/release").join(spec.name)).unwrap();
            assert!(bytes.len() <= spec.max_bytes, "{}", spec.name);
            stt_update::pe::validate_component(spec, &bytes).unwrap();
        }
    }

    #[cfg(not(debug_assertions))]
    #[test]
    fn release_embeds_and_runs_the_expected_helper_offline() {
        use std::io::Write;
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::time::Instant;

        let dir = tempdir().unwrap();
        let connect = dir.path().join("steamtools/connect");
        let helper = connect.join(stt_steamclient::CONNECT_HELPER_FILE_NAME);
        let host = fs::read("../../target/release/stbase.dll").unwrap();
        let sources = [
            env!("STT_CONNECT_HELPER"),
            "../../assets/steam_api64.dll",
            "../../assets/wintun.dll",
        ];
        assert_eq!(BUNDLE.len(), sources.len());
        let start = Instant::now();
        let mut handles = prepare(&helper).unwrap();
        let cold = start.elapsed();
        let start = Instant::now();
        drop(prepare(&helper).unwrap());
        let warm = start.elapsed();
        let mut packed = 0;
        for (item, source) in BUNDLE.iter().zip(sources) {
            assert!(host.windows(item.data.len()).any(|w| w == item.data));
            let original = fs::read(source).unwrap();
            let actual = fs::read(connect.join(item.name)).unwrap();
            assert!(original == actual, "{}", item.name);
            packed += item.data.len();
            eprintln!("{} {} -> {} bytes", item.name, item.size, item.data.len());
        }
        eprintln!("bundle={packed} bytes, cold={cold:?}, warm={warm:?}");
        assert_eq!(handles.len(), 3);
        assert_eq!(fs::read_dir(&connect).unwrap().count(), 3);

        // 模拟旧助手升级. 两个 DLL 保持只读锁, 确保只替换助手.
        drop(handles.remove(0));
        fs::write(&helper, b"old").unwrap();
        let _updated = prepare(&helper).unwrap();
        assert!(fs::read(&helper).unwrap() == fs::read(sources[0]).unwrap());

        // 仅走标准输入输出的关闭命令, 不触发 Steam 登录或网卡授权.
        let mut child = Command::new(&helper)
            .current_dir(&connect)
            .creation_flags(0x0800_0000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"{\"cmd\":\"shutdown\",\"id\":9}\n")
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        let reply = String::from_utf8(result.stdout).unwrap();
        assert!(reply.contains("\"id\":9") && reply.contains("\"ok\":true"));
    }
}
