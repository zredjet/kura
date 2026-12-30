//! Core ML モデルの静的ピン留めマニフェスト（M32b-1。ADR-288）。
//!
//! 全 URL は `https://huggingface.co/...` の不変コミット SHA 固定パス、全ファイルは実機検証済みの
//! 厳密バイト長と SHA-256 ダイジェストを持つ。

use serde::{Deserialize, Serialize};

use super::sha256::Sha256;

/// 許可する公式モデル配信先 URL プレフィックス（HTTPS のみ）。
pub const ALLOWED_URL_PREFIX: &str = "https://huggingface.co/";

/// 導入管理対象の Core ML モデル識別子。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum MlModelId {
    /// 内容に応じた修復（`LaMa512.mlpackage`、Apache-2.0）。
    #[serde(rename = "coreml.lama/1")]
    Lama,
    /// クリックで選ぶ（`apple/coreml-sam2.1-tiny`、Apache-2.0）。
    #[serde(rename = "coreml.sam2/1")]
    Sam2,
    /// 高品質切り抜き（`Thuul/birefnet-lite-coreml`、MIT）。
    #[serde(rename = "coreml.birefnet/1")]
    BiRefNet,
}

impl MlModelId {
    /// すべての Core ML モデル（表示順）。
    pub const ALL: [Self; 3] = [Self::Lama, Self::Sam2, Self::BiRefNet];

    /// 仕様・IPC 上の固定識別子文字列。
    pub const fn id(self) -> &'static str {
        match self {
            Self::Lama => "coreml.lama/1",
            Self::Sam2 => "coreml.sam2/1",
            Self::BiRefNet => "coreml.birefnet/1",
        }
    }

    /// 文字列からモデル識別子へ変換する。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "coreml.lama/1" => Some(Self::Lama),
            "coreml.sam2/1" => Some(Self::Sam2),
            "coreml.birefnet/1" => Some(Self::BiRefNet),
            _ => None,
        }
    }

    /// ファイルシステム上の安全なディレクトリ名（パス区切りや `.` を含まない）。
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Lama => "coreml-lama-1",
            Self::Sam2 => "coreml-sam2-1",
            Self::BiRefNet => "coreml-birefnet-1",
        }
    }
}

/// 取得するパッケージの形式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelPackageFormat {
    /// 1 つ以上の `.mlpackage` を取得し、`MLModel.compileModel` で `.mlmodelc` へ変換して配置する。
    MlPackageCompile,
    /// コンパイル済み `.mlmodelc` を直接取得・検証して配置する。
    PrecompiledMlModelC,
}

/// ダウンロード・検証対象の個別ファイル仕様。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelFileSpec {
    /// モデル一時ディレクトリからの相対パス（POSIX `/` 区切り）。
    pub rel_path: &'static str,
    /// コミット SHA 固定の HTTPS URL。
    pub url: &'static str,
    /// 厳密なバイト長。
    pub size_bytes: u64,
    /// 厳密な SHA-256（小文字 64 桁 16 進）。
    pub sha256: &'static str,
}

/// 導入完了後に配置される `.mlmodelc` バンドル仕様と推奨計算装置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledBundleSpec {
    /// コンパイル元の `.mlpackage` 相対ディレクトリ名（`PrecompiledMlModelC` では `None`）。
    pub source_mlpackage: Option<&'static str>,
    /// 配置先の `.mlmodelc` ディレクトリ名。
    pub compiled_name: &'static str,
    /// スパイク検証済みの推奨 `MLComputeUnits`（M32b-2..4 で固定使用）。
    pub compute_units: &'static str,
}

/// 静的ピン留めモデルマニフェスト。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelManifest {
    pub id: MlModelId,
    pub display_name: &'static str,
    pub summary: &'static str,
    pub format: ModelPackageFormat,
    pub license: &'static str,
    pub license_notice: Option<&'static str>,
    pub upstream_repo: &'static str,
    pub commit_sha: &'static str,
    pub bundles: &'static [CompiledBundleSpec],
    pub files: &'static [ModelFileSpec],
    /// コンパイル後のディスク占有目安（バイト）。
    pub estimated_disk_bytes: u64,
}

impl ModelManifest {
    /// ダウンロード合計バイト数（厳密和）。
    pub fn total_download_bytes(&self) -> u64 {
        self.files
            .iter()
            .fold(0u64, |acc, f| acc.saturating_add(f.size_bytes))
    }

    /// ソート済み `(rel_path, sha256, size_bytes)` に加え `format`・`bundles`（`compiled_name`,
    /// `source_mlpackage`, `compute_units`）を含めた決定的な SHA-256 ダイジェスト（64 桁 16 進）。
    /// 将来マニフェストを更新した際、別ディレクトリへクリーンに世代分離する。
    pub fn manifest_digest(&self) -> String {
        let mut entries: Vec<(&str, &str, u64)> = self
            .files
            .iter()
            .map(|f| (f.rel_path, f.sha256, f.size_bytes))
            .collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(b.0));

        let mut bundles: Vec<(&str, &str, &str)> = self
            .bundles
            .iter()
            .map(|b| {
                (
                    b.compiled_name,
                    b.source_mlpackage.unwrap_or(""),
                    b.compute_units,
                )
            })
            .collect();
        bundles.sort_unstable_by(|a, b| a.0.cmp(b.0));

        let format_tag = match self.format {
            ModelPackageFormat::MlPackageCompile => "mlpackage_compile",
            ModelPackageFormat::PrecompiledMlModelC => "precompiled_mlmodelc",
        };

        let mut h = Sha256::new();
        h.update(self.id.id().as_bytes());
        h.update(b"\n");
        h.update(self.commit_sha.as_bytes());
        h.update(b"\n");
        h.update(format_tag.as_bytes());
        h.update(b"\n");
        for (compiled, src, cu) in bundles {
            h.update(b"B\t");
            h.update(compiled.as_bytes());
            h.update(b"\t");
            h.update(src.as_bytes());
            h.update(b"\t");
            h.update(cu.as_bytes());
            h.update(b"\n");
        }
        for (rel, sha, size) in entries {
            h.update(b"F\t");
            h.update(rel.as_bytes());
            h.update(b"\t");
            h.update(sha.as_bytes());
            h.update(b"\t");
            h.update(size.to_string().as_bytes());
            h.update(b"\n");
        }
        h.finalize_hex()
    }

    /// 配置先フォルダ名に使う短縮ダイジェスト（先頭 16 桁 16 進）。
    pub fn manifest_digest_short(&self) -> String {
        self.manifest_digest().chars().take(16).collect()
    }
}

const LAMA_BUNDLES: &[CompiledBundleSpec] = &[CompiledBundleSpec {
    source_mlpackage: Some("LaMa512.mlpackage"),
    compiled_name: "LaMa512.mlmodelc",
    compute_units: "cpuAndGPU",
}];

const LAMA_FILES: &[ModelFileSpec] = &[
    ModelFileSpec {
        rel_path: "LaMa512.mlpackage/Manifest.json",
        url: "https://huggingface.co/heypatkay/solume-big-lama-coreml/resolve/c4358e4356b4c576a7fbfaabf27b5ffd5d9d7758/lama/LaMa512.mlpackage/Manifest.json",
        size_bytes: 617,
        sha256: "a2576a37183e5a04265456092e18271e165564bd2e6578f6091e404236f3069b",
    },
    ModelFileSpec {
        rel_path: "LaMa512.mlpackage/Data/com.apple.CoreML/model.mlmodel",
        url: "https://huggingface.co/heypatkay/solume-big-lama-coreml/resolve/c4358e4356b4c576a7fbfaabf27b5ffd5d9d7758/lama/LaMa512.mlpackage/Data/com.apple.CoreML/model.mlmodel",
        size_bytes: 1_323_980,
        sha256: "a50e4ed35d3588892615046a111d274451ee83d29e854175fc91acc1361ffdd1",
    },
    ModelFileSpec {
        rel_path: "LaMa512.mlpackage/Data/com.apple.CoreML/weights/weight.bin",
        url: "https://huggingface.co/heypatkay/solume-big-lama-coreml/resolve/c4358e4356b4c576a7fbfaabf27b5ffd5d9d7758/lama/LaMa512.mlpackage/Data/com.apple.CoreML/weights/weight.bin",
        size_bytes: 102_068_096,
        sha256: "4db509018e12aec710ab28d8ac1a88812665decf7511e538666590db3e5c88fb",
    },
];

const LAMA_MANIFEST: ModelManifest = ModelManifest {
    id: MlModelId::Lama,
    display_name: "LaMa 修復",
    summary: "ブラシで塗った不要物を周囲になじませて消す内容に応じた修復（512×512 クロップ）",
    format: ModelPackageFormat::MlPackageCompile,
    license: "Apache-2.0",
    license_notice: None,
    upstream_repo: "https://huggingface.co/heypatkay/solume-big-lama-coreml",
    commit_sha: "c4358e4356b4c576a7fbfaabf27b5ffd5d9d7758",
    bundles: LAMA_BUNDLES,
    files: LAMA_FILES,
    estimated_disk_bytes: 103_809_024,
};

const SAM2_BUNDLES: &[CompiledBundleSpec] = &[
    CompiledBundleSpec {
        source_mlpackage: Some("SAM2_1TinyImageEncoderFLOAT16.mlpackage"),
        compiled_name: "SAM2_1TinyImageEncoderFLOAT16.mlmodelc",
        compute_units: "cpuAndNeuralEngine",
    },
    CompiledBundleSpec {
        source_mlpackage: Some("SAM2_1TinyPromptEncoderFLOAT16.mlpackage"),
        compiled_name: "SAM2_1TinyPromptEncoderFLOAT16.mlmodelc",
        compute_units: "cpuOnly",
    },
    CompiledBundleSpec {
        source_mlpackage: Some("SAM2_1TinyMaskDecoderFLOAT16.mlpackage"),
        compiled_name: "SAM2_1TinyMaskDecoderFLOAT16.mlmodelc",
        compute_units: "cpuOnly",
    },
];

const SAM2_FILES: &[ModelFileSpec] = &[
    ModelFileSpec {
        rel_path: "SAM2_1TinyImageEncoderFLOAT16.mlpackage/Manifest.json",
        url: "https://huggingface.co/apple/coreml-sam2.1-tiny/resolve/39ae0a8a83e5e6cd196e804bf7cccc5f8171f306/SAM2_1TinyImageEncoderFLOAT16.mlpackage/Manifest.json",
        size_bytes: 617,
        sha256: "dd72aa75e3f2f92d0653696bf4d8350d87690d92b116b34912fe640f2b116e08",
    },
    ModelFileSpec {
        rel_path: "SAM2_1TinyImageEncoderFLOAT16.mlpackage/Data/com.apple.CoreML/model.mlmodel",
        url: "https://huggingface.co/apple/coreml-sam2.1-tiny/resolve/39ae0a8a83e5e6cd196e804bf7cccc5f8171f306/SAM2_1TinyImageEncoderFLOAT16.mlpackage/Data/com.apple.CoreML/model.mlmodel",
        size_bytes: 154_372,
        sha256: "6cbc50301ee3ff4a9366083f9647e1f06762759542d8dd0fac394ebc3682cce7",
    },
    ModelFileSpec {
        rel_path: "SAM2_1TinyImageEncoderFLOAT16.mlpackage/Data/com.apple.CoreML/weights/weight.bin",
        url: "https://huggingface.co/apple/coreml-sam2.1-tiny/resolve/39ae0a8a83e5e6cd196e804bf7cccc5f8171f306/SAM2_1TinyImageEncoderFLOAT16.mlpackage/Data/com.apple.CoreML/weights/weight.bin",
        size_bytes: 67_069_504,
        sha256: "eab96eb8ff35720c79eedc0cac2a4ef32d685f9c994c39736027078528c48a97",
    },
    ModelFileSpec {
        rel_path: "SAM2_1TinyPromptEncoderFLOAT16.mlpackage/Manifest.json",
        url: "https://huggingface.co/apple/coreml-sam2.1-tiny/resolve/39ae0a8a83e5e6cd196e804bf7cccc5f8171f306/SAM2_1TinyPromptEncoderFLOAT16.mlpackage/Manifest.json",
        size_bytes: 617,
        sha256: "0c0f9b80f0445017dac52f81e93aeb50b9c2c9918708c882df4a65671fda2bd4",
    },
    ModelFileSpec {
        rel_path: "SAM2_1TinyPromptEncoderFLOAT16.mlpackage/Data/com.apple.CoreML/model.mlmodel",
        url: "https://huggingface.co/apple/coreml-sam2.1-tiny/resolve/39ae0a8a83e5e6cd196e804bf7cccc5f8171f306/SAM2_1TinyPromptEncoderFLOAT16.mlpackage/Data/com.apple.CoreML/model.mlmodel",
        size_bytes: 20_618,
        sha256: "3a83c167d8bd63e80f86349a78c2ab0527ce97eca1f848a4ce57fe5351241fa3",
    },
    ModelFileSpec {
        rel_path: "SAM2_1TinyPromptEncoderFLOAT16.mlpackage/Data/com.apple.CoreML/weights/weight.bin",
        url: "https://huggingface.co/apple/coreml-sam2.1-tiny/resolve/39ae0a8a83e5e6cd196e804bf7cccc5f8171f306/SAM2_1TinyPromptEncoderFLOAT16.mlpackage/Data/com.apple.CoreML/weights/weight.bin",
        size_bytes: 2_101_056,
        sha256: "af466cf28ef8838f409c2bfd8cc0049b9efbf9db335d60a57dbfc5160af883f2",
    },
    ModelFileSpec {
        rel_path: "SAM2_1TinyMaskDecoderFLOAT16.mlpackage/Manifest.json",
        url: "https://huggingface.co/apple/coreml-sam2.1-tiny/resolve/39ae0a8a83e5e6cd196e804bf7cccc5f8171f306/SAM2_1TinyMaskDecoderFLOAT16.mlpackage/Manifest.json",
        size_bytes: 617,
        sha256: "dc6121b61ac560498080d55f9d5fb293cdb305f942a85adb5b71dc8e9d14a8aa",
    },
    ModelFileSpec {
        rel_path: "SAM2_1TinyMaskDecoderFLOAT16.mlpackage/Data/com.apple.CoreML/model.mlmodel",
        url: "https://huggingface.co/apple/coreml-sam2.1-tiny/resolve/39ae0a8a83e5e6cd196e804bf7cccc5f8171f306/SAM2_1TinyMaskDecoderFLOAT16.mlpackage/Data/com.apple.CoreML/model.mlmodel",
        size_bytes: 75_167,
        sha256: "4601f302d4c6936e15de3a22089c2afe1fa009ef703f82147ff829b4be677577",
    },
    ModelFileSpec {
        rel_path: "SAM2_1TinyMaskDecoderFLOAT16.mlpackage/Data/com.apple.CoreML/weights/weight.bin",
        url: "https://huggingface.co/apple/coreml-sam2.1-tiny/resolve/39ae0a8a83e5e6cd196e804bf7cccc5f8171f306/SAM2_1TinyMaskDecoderFLOAT16.mlpackage/Data/com.apple.CoreML/weights/weight.bin",
        size_bytes: 10_222_400,
        sha256: "f5a8635981199fa1199007ed6798c61a326288548b74553b3c2ddb932fcdc8de",
    },
];

const SAM2_MANIFEST: ModelManifest = ModelManifest {
    id: MlModelId::Sam2,
    display_name: "SAM 2.1 クリック選択",
    summary: "画像上の対象をクリック（追加・除外）して高精度に選択する Apple 公式モデル",
    format: ModelPackageFormat::MlPackageCompile,
    license: "Apache-2.0",
    license_notice: None,
    upstream_repo: "https://huggingface.co/apple/coreml-sam2.1-tiny",
    commit_sha: "39ae0a8a83e5e6cd196e804bf7cccc5f8171f306",
    bundles: SAM2_BUNDLES,
    files: SAM2_FILES,
    estimated_disk_bytes: 79_586_918,
};

const BIREFNET_BUNDLES: &[CompiledBundleSpec] = &[CompiledBundleSpec {
    source_mlpackage: None,
    compiled_name: "birefnet-lite.mlmodelc",
    compute_units: "cpuAndGPU",
}];

const BIREFNET_FILES: &[ModelFileSpec] = &[
    ModelFileSpec {
        rel_path: "birefnet-lite.mlmodelc/coremldata.bin",
        url: "https://huggingface.co/Thuul/birefnet-lite-coreml/resolve/4b516d95f0034632196f7068caad47a8f8bc8e6a/birefnet-lite.mlmodelc/coremldata.bin",
        size_bytes: 756,
        sha256: "f4052be3d5453bf3e5a4db4fa66af59f368454c798875fdd5d4a16330280237b",
    },
    ModelFileSpec {
        rel_path: "birefnet-lite.mlmodelc/metadata.json",
        url: "https://huggingface.co/Thuul/birefnet-lite-coreml/resolve/4b516d95f0034632196f7068caad47a8f8bc8e6a/birefnet-lite.mlmodelc/metadata.json",
        size_bytes: 2_691,
        sha256: "70dcac3d728b199f9297a0868424278a0d4c97c698cb5cc17b07d0c76468839e",
    },
    ModelFileSpec {
        rel_path: "birefnet-lite.mlmodelc/model.mil",
        url: "https://huggingface.co/Thuul/birefnet-lite-coreml/resolve/4b516d95f0034632196f7068caad47a8f8bc8e6a/birefnet-lite.mlmodelc/model.mil",
        size_bytes: 728_984,
        sha256: "44d9fae4699e333e25bf97036bdf0f6323727f90dfac64d6d30e8e1ab945a699",
    },
    ModelFileSpec {
        rel_path: "birefnet-lite.mlmodelc/analytics/coremldata.bin",
        url: "https://huggingface.co/Thuul/birefnet-lite-coreml/resolve/4b516d95f0034632196f7068caad47a8f8bc8e6a/birefnet-lite.mlmodelc/analytics/coremldata.bin",
        size_bytes: 243,
        sha256: "c06097d1c6967e1c6c6834e78c2940c9717ce6935c5b7731b65a79e25004e35c",
    },
    ModelFileSpec {
        rel_path: "birefnet-lite.mlmodelc/weights/weight.bin",
        url: "https://huggingface.co/Thuul/birefnet-lite-coreml/resolve/4b516d95f0034632196f7068caad47a8f8bc8e6a/birefnet-lite.mlmodelc/weights/weight.bin",
        size_bytes: 98_315_504,
        sha256: "d638a6c69c4abee09ab1d0679b98fcf16fecc58372093e988568418b990681d4",
    },
];

const BIREFNET_MANIFEST: ModelManifest = ModelManifest {
    id: MlModelId::BiRefNet,
    display_name: "BiRefNet 高品質切り抜き",
    summary: "イラストや細い髪・輪郭を高精度に切り抜く背景削除モデル（1024×1024）",
    format: ModelPackageFormat::PrecompiledMlModelC,
    license: "MIT",
    license_notice: Some(
        "モデル重み自体は MIT ライセンスで商用利用可と配布元に記載されていますが、上流 BiRefNet の学習用データセットの一部に研究・非商用限定のものが含まれる旨が明記されています。商用利用時は配布元の記載をご確認ください。",
    ),
    upstream_repo: "https://huggingface.co/Thuul/birefnet-lite-coreml",
    commit_sha: "4b516d95f0034632196f7068caad47a8f8bc8e6a",
    bundles: BIREFNET_BUNDLES,
    files: BIREFNET_FILES,
    estimated_disk_bytes: 99_048_178,
};

const ALL_MANIFESTS: &[&ModelManifest] = &[&LAMA_MANIFEST, &SAM2_MANIFEST, &BIREFNET_MANIFEST];

/// 指定モデルの静的マニフェストを返す。
pub const fn manifest(id: MlModelId) -> &'static ModelManifest {
    match id {
        MlModelId::Lama => &LAMA_MANIFEST,
        MlModelId::Sam2 => &SAM2_MANIFEST,
        MlModelId::BiRefNet => &BIREFNET_MANIFEST,
    }
}

/// すべての静的マニフェストを返す。
pub const fn all_manifests() -> &'static [&'static ModelManifest] {
    ALL_MANIFESTS
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn manifests_have_pinned_https_urls_valid_sha256_and_unique_paths() {
        assert_eq!(all_manifests().len(), MlModelId::ALL.len());
        let mut seen_slugs = BTreeSet::new();
        for id in MlModelId::ALL {
            assert_eq!(MlModelId::parse(id.id()), Some(id));
            assert!(seen_slugs.insert(id.slug()));
            assert!(!id.slug().contains('/') && !id.slug().contains('.'));

            let m = manifest(id);
            assert_eq!(m.id, id);
            assert_eq!(m.commit_sha.len(), 40);
            assert!(m.commit_sha.chars().all(|c| c.is_ascii_hexdigit()));
            assert!(m.upstream_repo.starts_with(ALLOWED_URL_PREFIX));
            assert!(!m.bundles.is_empty());
            assert!(!m.files.is_empty());
            assert!(m.total_download_bytes() > 0);
            assert_eq!(m.manifest_digest().len(), 64);
            assert_eq!(m.manifest_digest_short().len(), 16);

            let mut seen_paths = BTreeSet::new();
            for f in m.files {
                assert!(f.url.starts_with(ALLOWED_URL_PREFIX), "{}", f.url);
                assert!(f.url.contains(m.commit_sha), "unpinned URL: {}", f.url);
                assert!(f.size_bytes > 0);
                assert_eq!(f.sha256.len(), 64);
                assert!(
                    f.sha256
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                    "invalid sha256: {}",
                    f.sha256
                );
                assert!(!f.rel_path.starts_with('/'));
                assert!(!f.rel_path.contains(".."));
                assert!(seen_paths.insert(f.rel_path));
            }
            for b in m.bundles {
                assert!(b.compiled_name.ends_with(".mlmodelc"));
                match m.format {
                    ModelPackageFormat::MlPackageCompile => {
                        let pkg = b.source_mlpackage.expect("source_mlpackage required");
                        assert!(pkg.ends_with(".mlpackage"));
                        assert!(
                            m.files.iter().any(|f| f.rel_path.starts_with(pkg)),
                            "bundle {pkg} has no files"
                        );
                    }
                    ModelPackageFormat::PrecompiledMlModelC => {
                        assert!(b.source_mlpackage.is_none());
                        assert!(
                            m.files
                                .iter()
                                .any(|f| f.rel_path.starts_with(b.compiled_name)),
                            "precompiled bundle {} has no files",
                            b.compiled_name
                        );
                    }
                }
            }
        }
        assert!(manifest(MlModelId::BiRefNet).license_notice.is_some());
        assert_eq!(MlModelId::parse("unknown/1"), None);

        // format や compute_units の変更が manifest_digest に反映されること（L10）
        let base = LAMA_MANIFEST;
        let mut diff_fmt = base;
        diff_fmt.format = ModelPackageFormat::PrecompiledMlModelC;
        assert_ne!(base.manifest_digest(), diff_fmt.manifest_digest());

        const ALT_BUNDLES: &[CompiledBundleSpec] = &[CompiledBundleSpec {
            source_mlpackage: Some("LaMa512.mlpackage"),
            compiled_name: "LaMa512.mlmodelc",
            compute_units: "cpuOnly",
        }];
        let mut diff_cu = base;
        diff_cu.bundles = ALT_BUNDLES;
        assert_ne!(base.manifest_digest(), diff_cu.manifest_digest());
    }
}
