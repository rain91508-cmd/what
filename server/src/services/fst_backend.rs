//! FST 读取后端抽象层
//! 
//! 支持两种后端：
//! - fstapi: 使用 C 语言绑定的 fstapi 库
//! - fst-reader: 使用纯 Rust 实现的 fst-reader 库

use crate::error::{Result, ServerError};
use crate::services::wave_data::{SignalWaveData, Transition, SignalValueType};
use std::path::PathBuf;

/// FST 读取后端 trait (新的抽象接口)
#[async_trait::async_trait]
pub trait FstReader: Send + Sync {
    /// 读取信号数据
    async fn read_signal_data(
        &self,
        wave_path: &PathBuf,
        signal_name: &str,
        lod: crate::services::wave_data::LodLevel,
        time_start: u64,
        time_end: u64,
    ) -> Result<SignalWaveData>;
    
    /// 获取文件信息
    async fn get_file_info(&self, wave_path: &PathBuf) -> Result<FstFileInfo>;
}

/// FST 文件信息
#[derive(Debug, Clone)]
pub struct FstFileInfo {
    pub start_time: u64,
    pub end_time: u64,
    pub signal_count: usize,
    pub version: String,
    pub date: String,
    pub timescale_exponent: i8,
}

/// fstapi 后端实现
pub struct FstApiBackend;

#[async_trait::async_trait]
impl FstReader for FstApiBackend {
    async fn read_signal_data(
        &self,
        wave_path: &PathBuf,
        signal_name: &str,
        lod: crate::services::wave_data::LodLevel,
        time_start: u64,
        time_end: u64,
    ) -> Result<SignalWaveData> {
        let path_str = wave_path.to_string_lossy().to_string();
        let signal_name = signal_name.to_string();
        let lod_level = lod.0;

        tokio::task::spawn_blocking(move || {
            use crate::services::wave_data::LodPyramidGenerator;
            use crate::services::wave_data::LodConfig;
            
            let mut reader = fstapi::Reader::open(&path_str)
                .map_err(|e| ServerError::Internal(format!("无法打开 FST 文件: {}", e)))?;

            // 查找信号
            let mut signal_handle = None;
            let mut signal_width = 1u16;

            for var_result in reader.vars() {
                let (name, var) = var_result
                    .map_err(|e| ServerError::Internal(format!("读取变量失败: {}", e)))?;

                if name == signal_name {
                    signal_handle = Some(var.handle());
                    signal_width = var.length() as u16;
                    break;
                }
            }

            let handle = signal_handle.ok_or_else(|| {
                ServerError::SignalNotFound(signal_name.clone())
            })?;

            // 读取信号波形数据
            let handle_idx: u32 = handle.into();
            let mut signal_data = SignalWaveData::new(handle_idx, signal_width, SignalValueType::Numeric);
            
            // 设置 mask 只读取目标信号
            reader.set_mask(handle);
            
            // 读取完整数据
            let mut full_signal_data = SignalWaveData::new(handle_idx, signal_width, SignalValueType::Numeric);
            reader.for_each_block(|time, h, value, _var_len| {
                if h == handle {
                    let transition = Transition::from_fst(time, value, SignalValueType::Numeric);
                    full_signal_data.add_transition(transition);
                }
            }).map_err(|e| ServerError::Internal(format!("读取完整波形数据失败: {:?}", e)))?;

            // 读取时间范围内的数据
            reader.set_time_range_limit(time_start, time_end);
            reader.for_each_block(|time, h, value, _var_len| {
                if h == handle {
                    let transition = Transition::from_fst(time, value, SignalValueType::Numeric);
                    signal_data.add_transition(transition);
                }
            }).map_err(|e| ServerError::Internal(format!("读取波形数据失败: {:?}", e)))?;

            // 如果时间范围内没有数据，使用完整数据的边界值
            if signal_data.transitions.is_empty() {
                if let Some(boundary_trans) = full_signal_data.value_at(time_start) {
                    signal_data.add_transition(Transition {
                        time: time_start,
                        value: boundary_trans.value.clone(),
                    });
                }
            }

            // 生成 LoD 数据
            let config = LodConfig::default();
            let lod_data = LodPyramidGenerator::new(config).generate_level(&signal_data, lod);

            Ok::<_, ServerError>(lod_data)
        })
        .await
        .map_err(|e| ServerError::Internal(format!("任务执行失败: {}", e)))?
    }
    
    async fn get_file_info(&self, wave_path: &PathBuf) -> Result<FstFileInfo> {
        let path_str = wave_path.to_string_lossy().to_string();
        
        tokio::task::spawn_blocking(move || {
            let mut reader = fstapi::Reader::open(&path_str)
                .map_err(|e| ServerError::Internal(format!("无法打开 FST 文件: {}", e)))?;
            
            // 获取时间范围
            let start_time = reader.start_time();
            let end_time = reader.end_time();
            
            // 统计信号数量
            let mut signal_count = 0;
            for _ in reader.vars() {
                signal_count += 1;
            }
            
            Ok(FstFileInfo {
                start_time,
                end_time,
                signal_count,
                version: reader.version().unwrap_or("Unknown").to_string(),
                date: reader.date().unwrap_or("Unknown").to_string(),
                timescale_exponent: reader.timescale() as i8,
            })
        })
        .await
        .map_err(|e| ServerError::Internal(format!("任务执行失败: {}", e)))?
    }
}

/// fst-reader 后端实现
pub struct FstReaderBackend;

#[async_trait::async_trait]
impl FstReader for FstReaderBackend {
    async fn read_signal_data(
        &self,
        wave_path: &PathBuf,
        signal_name: &str,
        lod: crate::services::wave_data::LodLevel,
        time_start: u64,
        time_end: u64,
    ) -> Result<SignalWaveData> {
        // structural mirror of the fstapi multi-signal pipeline
        // (generate_lod_from_cached_data in wave_service.rs), which
        // is this function's only production consumer path
        // (get_wave_data_multi's per-signal loop): full transition
        // read, filter to [aligned_start, time_end), start value =
        // last transition at or before time_start, shared
        // LodPyramidGenerator over [aligned_start, time_end), and
        // the start value prepended as BOUNDARY_TIME_START. Signal
        // ids are the 1-based FST handles, as fstapi reports them.
        use crate::services::wave_data::{ChunkSerializer, LodConfig, LodPyramidGenerator, SignalValue, SignalValueType, Transition};
        use fst_reader::{FstHierarchyEntry, FstReader, FstScopeType, FstSignalHandle, FstSignalValue};
        use std::fs::File;
        use std::io::BufReader;

        let path = wave_path.clone();
        let signal_name = signal_name.to_string();

        tokio::task::spawn_blocking(move || {
            let file = File::open(&path)
                .map_err(|e| ServerError::Internal(format!("无法打开 FST 文件: {}", e)))?;
            let buf_reader = BufReader::new(file);
            let mut reader = FstReader::open(buf_reader)
                .map_err(|e| ServerError::Internal(format!("无法读取 FST 文件: {:?}", e)))?;

            // 查找信号（作用域跟踪的精确全路径匹配）
            let mut target: Option<(FstSignalHandle, u32)> = None;
            let mut scope_stack: Vec<String> = Vec::new();
            reader.read_hierarchy(|entry| {
                match entry {
                    FstHierarchyEntry::Scope { tpe, name, .. } => {
                        scope_stack.push(name.to_string()); // all scopes extend the path, as fstapi names them
                    }
                    FstHierarchyEntry::UpScope => {
                        scope_stack.pop();
                    }
                    FstHierarchyEntry::Var { name, handle, length, .. } => {
                        let full_path = if scope_stack.is_empty() {
                            name.to_string()
                        } else {
                            format!("{}.{}", scope_stack.join("."), name)
                        };
                        if full_path == signal_name {
                            target = Some((FstSignalHandle::from_index(handle.get_index()), length));
                        }
                    }
                    _ => {}
                }
            }).map_err(|e| ServerError::Internal(format!("读取层次结构失败: {:?}", e)))?;

            let (handle, width) = target.ok_or_else(|| {
                ServerError::SignalNotFound(signal_name.clone())
            })?;
            let width16 = width as u16;
            let id = handle.get_index() as u32 + 1;

            // 读取完整数据
            let mut full_signal_data = SignalWaveData::new(id, width16, SignalValueType::Numeric);
            let full_filter = fst_reader::FstFilter {
                start: 0,
                end: None,
                include: Some(vec![handle.clone()]),
            };
            reader.read_signals(&full_filter, |time, _handle, value| {
                let value_str = match value {
                    FstSignalValue::String(bytes) => String::from_utf8_lossy(bytes).to_string(),
                    FstSignalValue::Real(v) => format!("{}", v),
                };
                full_signal_data.add_transition(Transition {
                    time,
                    value: SignalValue::Numeric(value_str),
                });
            }).map_err(|e| ServerError::Internal(format!("读取完整波形数据失败: {:?}", e)))?;

            // 计算对齐后的起始地址
            let bucket_size = lod.bucket_size() as u64;
            let aligned_start = (time_start / bucket_size) * bucket_size;

            // 过滤时间范围内的 transitions: [aligned_start, time_end)
            let mut signal_data = SignalWaveData::new(id, width16, SignalValueType::Numeric);
            for trans in &full_signal_data.transitions {
                if trans.time >= aligned_start && trans.time < time_end {
                    signal_data.add_transition(trans.clone());
                }
            }

            // Start Value: time_start 之前（含）的最后一个值
            let start_value = {
                let mut last_value = None;
                for trans in &full_signal_data.transitions {
                    if trans.time <= time_start {
                        last_value = Some(trans.value.clone());
                    } else {
                        break;
                    }
                }
                last_value.unwrap_or_else(|| {
                    if width16 == 1 {
                        SignalValue::Numeric("X".to_string())
                    } else {
                        SignalValue::Numeric(format!("b{}", "X".repeat(width16 as usize)))
                    }
                })
            };

            // 生成 LoD 数据
            let mut lod_data = LodPyramidGenerator::new(LodConfig::default())
                .generate_level_with_range(&signal_data, lod, aligned_start, time_end);

            // 添加 Start Value
            lod_data.transitions.insert(0, Transition {
                time: ChunkSerializer::BOUNDARY_TIME_START,
                value: start_value,
            });

            Ok::<_, ServerError>(lod_data)
        })
        .await
        .map_err(|e| ServerError::Internal(format!("任务执行失败: {}", e)))?
    }

    async fn get_file_info(&self, wave_path: &PathBuf) -> Result<FstFileInfo> {
        use fst_reader::{FstReader, FstHierarchyEntry};
        use std::fs::File;
        use std::io::BufReader;
        
        let path = wave_path.clone();
        
        tokio::task::spawn_blocking(move || {
            let file = File::open(&path)
                .map_err(|e| ServerError::Internal(format!("无法打开 FST 文件: {}", e)))?;
            let buf_reader = BufReader::new(file);
            let mut reader = FstReader::open(buf_reader)
                .map_err(|e| ServerError::Internal(format!("无法读取 FST 文件: {:?}", e)))?;
            
            let header = reader.get_header();
            let start_time = header.start_time;
            let end_time = header.end_time;
            
            // 统计信号数量
            let mut signal_count = 0;
            reader.read_hierarchy(|entry| {
                if let FstHierarchyEntry::Var { .. } = entry {
                    signal_count += 1;
                }
            }).ok();
            
            Ok(FstFileInfo {
                start_time,
                end_time,
                signal_count,
                version: header.version.clone(),
                date: header.date.clone(),
                timescale_exponent: header.timescale_exponent,
            })
        })
        .await
        .map_err(|e| ServerError::Internal(format!("任务执行失败: {}", e)))?
    }
}

/// 创建 FST 后端实例
pub fn create_reader_backend(backend_type: &str) -> Box<dyn FstReader> {
    match backend_type {
        "fst-reader" => Box::new(FstReaderBackend),
        _ => Box::new(FstApiBackend),  // 默认使用 fstapi
    }
}
