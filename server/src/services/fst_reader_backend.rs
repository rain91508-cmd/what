//! FST Reader Backend - Optimized implementations for different LoD levels

use crate::error::{Result, ServerError};
use crate::services::wave_data::{ChunkSerializer, LodConfig, LodPyramidGenerator, SignalWaveData, Transition, SignalValueType, SignalValue};

use crate::services::LodLevel;
use crate::services::fst_reader_cache::FstReaderCache;
use fst_reader::{FstReader, FstHierarchyEntry, FstScopeType, FstSignalHandle, FstFilter, FstSignalValue};
use std::collections::HashMap;
use std::io::BufReader;
use std::path::PathBuf;
use std::fs::File;
use tracing::debug;

/// 信号信息
#[derive(Debug, Clone)]
struct SignalInfo {
    name: String,
    handle: FstSignalHandle,
    width: u32,
}

/// 使用 fst-reader 批量读取多个信号数据（主入口）
/// 
/// 根据 LoD 选择不同的实现策略：
/// - LoD = 0: 使用 read_signals 读取所有 transitions
/// - LoD <= 10: 使用流式处理，边读取边计算 bucket first/last
/// - LoD > 10: 对每个 bucket 单独调用 read_range_boundary_values
/// 
/// # 参数
/// - `cache`: FST Reader 缓存
/// - `wave_path`: FST 文件路径
/// - `signal_names`: 信号名称列表
/// - `lod`: LoD 级别
/// - `time_start`: 开始时间
/// - `num_buckets`: bucket 数量（用于计算 time_end）
pub async fn read_signals_data_fst_reader_batch(
    cache: &FstReaderCache,
    wave_path: &PathBuf,
    signal_names: &[String],
    lod: LodLevel,
    time_start: u64,
    num_buckets: usize,
) -> Result<Vec<SignalWaveData>> {
    let lod_level = lod.0;
    let bucket_size = 2u64.pow(lod_level);
    let aligned_start = (time_start / bucket_size) * bucket_size;
    let time_end = aligned_start + num_buckets as u64 * bucket_size;
    
    if lod_level == 0 {
        // LoD 0: 读取所有 transitions
        read_signals_data_fst_reader_batch_lod0(cache, wave_path, signal_names, time_start, time_end).await
    } else {
        // LoD > 0: 统一使用 lod_low 流式处理
        read_signals_data_fst_reader_batch_lod_low(cache, wave_path, signal_names, lod, time_start, time_end, num_buckets).await
    }
}

/// LoD = 0: 读取所有 transitions
async fn read_signals_data_fst_reader_batch_lod0(
    cache: &FstReaderCache,
    wave_path: &PathBuf,
    signal_names: &[String],
    time_start: u64,
    time_end: u64,
) -> Result<Vec<SignalWaveData>> {
    let path = wave_path.clone();
    let signal_names: Vec<String> = signal_names.to_vec();
    let path_str = path.to_string_lossy().to_string();
    
    // 从缓存获取 reader
    let reader_arc = cache.get_or_create(&path_str).await?;
    
    tokio::task::spawn_blocking(move || {
        // 获取 reader 的锁
        let rt = tokio::runtime::Handle::current();
        let mut reader = rt.block_on(reader_arc.lock());

        // 查找所有信号
        let signal_infos = find_signals(&mut *reader, &signal_names)?;
        
        if signal_infos.is_empty() {
            return Ok(Vec::new());
        }

        let handles: Vec<FstSignalHandle> = signal_infos.iter()
            .map(|info| info.handle.clone())
            .collect();

        // 读取所有 transitions
        let filter = FstFilter {
            start: time_start,
            end: Some(time_end),
            include: Some(handles.clone()),
        };

        let mut result_map: HashMap<FstSignalHandle, SignalWaveData> = HashMap::new();
        
        for info in &signal_infos {
            result_map.insert(
                info.handle.clone(),
                SignalWaveData::new(
                    info.handle.get_index() as u32,
                    info.width as u16,
                    SignalValueType::Numeric,
                ),
            );
        }

        reader.read_signals(&filter, |time, handle, value| {
            if let Some(signal_data) = result_map.get_mut(&handle) {
                let value_str = match value {
                    FstSignalValue::String(b) => String::from_utf8_lossy(b).to_string(),
                    FstSignalValue::Real(v) => format!("{}", v),
                };
                signal_data.add_transition(Transition {
                    time,
                    value: SignalValue::Numeric(value_str),
                });
            }
        }).map_err(|e| ServerError::Internal(format!("读取信号数据失败: {:?}", e)))?;

        // 按原始请求顺序返回
        let ordered_results: Vec<SignalWaveData> = signal_names.iter()
            .filter_map(|name| {
                signal_infos.iter()
                    .find(|info| info.name == *name)
                    .and_then(|info| result_map.get(&info.handle).cloned())
            })
            .collect();

        Ok(ordered_results)
    })
    .await
    .map_err(|e| ServerError::Internal(format!("任务执行失败: {}", e)))?
}

/// LoD 1-10: 使用 read_signals_in_range 读取所有 transitions，记录 first/last 及其时间戳
pub async fn read_signals_data_fst_reader_batch_lod_low(
    cache: &FstReaderCache,
    wave_path: &PathBuf,
    signal_names: &[String],
    lod: LodLevel,
    time_start: u64,
    time_end: u64,
    num_buckets: usize,
) -> Result<Vec<SignalWaveData>> {
    let path = wave_path.clone();
    let signal_names: Vec<String> = signal_names.to_vec();
    let lod_level = lod.0;
    let path_str = path.to_string_lossy().to_string();
    
    // 从缓存获取 reader
    let reader_arc = cache.get_or_create(&path_str).await?;
    
    tokio::task::spawn_blocking(move || {
        // 获取 reader 的锁
        let rt = tokio::runtime::Handle::current();
        let mut reader = rt.block_on(reader_arc.lock());

        // 查找所有信号
        let signal_infos = find_signals(&mut *reader, &signal_names)?;
        
        if signal_infos.is_empty() {
            return Ok(Vec::new());
        }

        let handles: Vec<FstSignalHandle> = signal_infos.iter()
            .map(|info| info.handle.clone())
            .collect();

        // 计算 bucket 参数
        let bucket_size = 2u64.pow(lod_level);
        let aligned_start = (time_start / bucket_size) * bucket_size;

        // 读取 pre-start values
        let pre_start_filter = FstFilter {
            start: 0,
            end: Some(time_start),
            include: Some(handles.clone()),
        };
        let pre_start_values = reader.read_pre_start_values(&pre_start_filter)
            .map_err(|e| ServerError::Internal(format!("读取 pre-start 值失败: {:?}", e)))?;

        // 初始化 bucket 状态（记录 first/last 的值和时间戳）
        let mut bucket_first_value: HashMap<FstSignalHandle, Vec<Option<String>>> = HashMap::new();
        let mut bucket_first_time: HashMap<FstSignalHandle, Vec<Option<u64>>> = HashMap::new();
        let mut bucket_last_value: HashMap<FstSignalHandle, Vec<Option<String>>> = HashMap::new();
        let mut bucket_last_time: HashMap<FstSignalHandle, Vec<Option<u64>>> = HashMap::new();
        
        for info in &signal_infos {
            bucket_first_value.insert(info.handle.clone(), vec![None; num_buckets]);
            bucket_first_time.insert(info.handle.clone(), vec![None; num_buckets]);
            bucket_last_value.insert(info.handle.clone(), vec![None; num_buckets]);
            bucket_last_time.insert(info.handle.clone(), vec![None; num_buckets]);
        }

        // 使用 read_signals_in_range 一次性读取整个范围的 transitions
        let range_filter = FstFilter {
            start: aligned_start,
            end: Some(time_end.saturating_sub(1)),
            include: Some(handles.clone()),
        };

        reader.read_signals_in_range(&range_filter, |time, handle, value| {
            // 计算 bucket index
            let bucket_idx = ((time - aligned_start) / bucket_size) as usize;
            // bucket index 必须在有效范围内 [0, num_buckets-1]
            if bucket_idx < num_buckets {
                let value_str = match value {
                    FstSignalValue::String(b) => String::from_utf8_lossy(b).to_string(),
                    FstSignalValue::Real(v) => format!("{}", v),
                };
                
                // 更新 first（如果还没有值）
                if let Some(first_vec) = bucket_first_value.get_mut(&handle) {
                    if first_vec[bucket_idx].is_none() {
                        first_vec[bucket_idx] = Some(value_str.clone());
                        // 记录 first 的时间戳
                        if let Some(time_vec) = bucket_first_time.get_mut(&handle) {
                            time_vec[bucket_idx] = Some(time);
                        }
                    }
                }
                
                // 更新 last（总是更新）
                if let Some(last_vec) = bucket_last_value.get_mut(&handle) {
                    last_vec[bucket_idx] = Some(value_str);
                    // 记录 last 的时间戳
                    if let Some(time_vec) = bucket_last_time.get_mut(&handle) {
                        time_vec[bucket_idx] = Some(time);
                    }
                }
            }
        }).map_err(|e| ServerError::Internal(format!("读取信号数据失败: {:?}", e)))?;

        // 构建结果
        let mut result_map: HashMap<String, SignalWaveData> = HashMap::new();
        
        for info in &signal_infos {
            let mut signal_data = SignalWaveData::new(
                info.handle.get_index() as u32,
                info.width as u16,
                SignalValueType::Numeric,
            );

            // 添加 start value
            let start_value = pre_start_values.string_values.iter()
                .find(|v| v.handle == info.handle)
                .map(|v| String::from_utf8_lossy(&v.value).to_string())
                .or_else(|| {
                    pre_start_values.real_values.iter()
                        .find(|v| v.handle == info.handle)
                        .map(|v| format!("{}", v.value))
                })
                .unwrap_or_else(|| "X".to_string());

            signal_data.add_transition(Transition {
                time: u64::MAX, // 特殊时间戳表示 start value
                value: SignalValue::Numeric(start_value),
            });

            // 添加每个 bucket 的 first/last（使用实际的 transition 时间戳）
            if let (Some(first_val_vec), Some(first_time_vec), Some(last_val_vec), Some(last_time_vec)) = 
                (bucket_first_value.get(&info.handle), bucket_first_time.get(&info.handle), 
                 bucket_last_value.get(&info.handle), bucket_last_time.get(&info.handle)) {
                for bucket_idx in 0..num_buckets {
                    if let (Some(first_val), Some(first_time), Some(last_val), Some(last_time)) = 
                        (&first_val_vec[bucket_idx], &first_time_vec[bucket_idx], 
                         &last_val_vec[bucket_idx], &last_time_vec[bucket_idx]) {
                        debug!("LOD_LOW bucket_idx={}, first_time={}, first_val={}, last_time={}, last_val={}",
                            bucket_idx, first_time, first_val, last_time, last_val);
                        
                        // first（使用实际的 first transition 时间）
                        signal_data.add_transition(Transition {
                            time: *first_time,
                            value: SignalValue::Numeric(first_val.clone()),
                        });
                        
                        // last（如果不同于 first，使用实际的 last transition 时间）
                        if first_val != last_val || first_time != last_time {
                            signal_data.add_transition(Transition {
                                time: *last_time,
                                value: SignalValue::Numeric(last_val.clone()),
                            });
                        }
                    }
                }
            }

            result_map.insert(info.name.clone(), signal_data);
        }

        // 按原始请求顺序返回
        let ordered_results: Vec<SignalWaveData> = signal_names.iter()
            .filter_map(|name| result_map.get(name).cloned())
            .collect();

        Ok(ordered_results)
    })
    .await
    .map_err(|e| ServerError::Internal(format!("任务执行失败: {}", e)))?
}

/// LoD > 10: 对每个 bucket 单独调用 read_range_boundary_values
pub async fn read_signals_data_fst_reader_batch_lod_high(
    cache: &FstReaderCache,
    wave_path: &PathBuf,
    signal_names: &[String],
    lod: LodLevel,
    time_start: u64,
    time_end: u64,
    num_buckets: usize,
) -> Result<Vec<SignalWaveData>> {
    let path = wave_path.clone();
    let signal_names: Vec<String> = signal_names.to_vec();
    let lod_level = lod.0;
    let path_str = path.to_string_lossy().to_string();
    
    // 从缓存获取 reader
    let reader_arc = cache.get_or_create(&path_str).await?;
    
    tokio::task::spawn_blocking(move || {
        // 获取 reader 的锁
        let rt = tokio::runtime::Handle::current();
        let mut reader = rt.block_on(reader_arc.lock());

        // 查找所有信号
        let signal_infos = find_signals(&mut *reader, &signal_names)?;
        
        if signal_infos.is_empty() {
            return Ok(Vec::new());
        }

        let handles: Vec<FstSignalHandle> = signal_infos.iter()
            .map(|info| info.handle.clone())
            .collect();

        // 计算 bucket 参数
        let bucket_size = 2u64.pow(lod_level);
        let aligned_start = (time_start / bucket_size) * bucket_size;

        // 读取 pre-start values
        let pre_start_filter = FstFilter {
            start: 0,
            end: Some(time_start),
            include: Some(handles.clone()),
        };
        let pre_start_values = reader.read_pre_start_values(&pre_start_filter)
            .map_err(|e| ServerError::Internal(format!("读取 pre-start 值失败: {:?}", e)))?;

        // 初始化 bucket 状态（记录 first/last 的值和时间戳）
        let mut bucket_first_value: HashMap<FstSignalHandle, Vec<Option<String>>> = HashMap::new();
        let mut bucket_first_time: HashMap<FstSignalHandle, Vec<Option<u64>>> = HashMap::new();
        let mut bucket_last_value: HashMap<FstSignalHandle, Vec<Option<String>>> = HashMap::new();
        let mut bucket_last_time: HashMap<FstSignalHandle, Vec<Option<u64>>> = HashMap::new();
        
        for info in &signal_infos {
            bucket_first_value.insert(info.handle.clone(), vec![None; num_buckets]);
            bucket_first_time.insert(info.handle.clone(), vec![None; num_buckets]);
            bucket_last_value.insert(info.handle.clone(), vec![None; num_buckets]);
            bucket_last_time.insert(info.handle.clone(), vec![None; num_buckets]);
        }

        // 对每个 bucket 单独调用 read_range_boundary_values
        // 注意：read_range_boundary_values 是两端包含 [start, end]
        // 但为了和 lod_low 保持一致（左闭右开），我们将 end 设为 bucket_end - 1
        for bucket_idx in 0..num_buckets {
            let bucket_start = aligned_start + bucket_idx as u64 * bucket_size;
            let bucket_end = bucket_start + bucket_size;

            // 最后一个 bucket 包含到 time_end，其他 bucket 不包含右边界
            let filter_end = if bucket_idx == num_buckets - 1 {
                time_end
            } else {
                bucket_end - 1
            };

            let boundary_filter = FstFilter {
                start: bucket_start,
                end: Some(filter_end),
                include: Some(handles.clone()),
            };

            let boundary_values = reader.read_range_boundary_values(&boundary_filter)
                .map_err(|e| ServerError::Internal(format!("读取 bucket {} 边界值失败: {:?}", bucket_idx, e)))?;

            // 更新 bucket first（记录值和时间戳）
            if let Some(first) = &boundary_values.first {
                for val in &first.string_values {
                    if let (Some(val_vec), Some(time_vec)) = (bucket_first_value.get_mut(&val.handle), bucket_first_time.get_mut(&val.handle)) {
                        val_vec[bucket_idx] = Some(String::from_utf8_lossy(&val.value).to_string());
                        time_vec[bucket_idx] = Some(val.time);
                    }
                }
                for val in &first.real_values {
                    if let (Some(val_vec), Some(time_vec)) = (bucket_first_value.get_mut(&val.handle), bucket_first_time.get_mut(&val.handle)) {
                        val_vec[bucket_idx] = Some(format!("{}", val.value));
                        time_vec[bucket_idx] = Some(val.time);
                    }
                }
            }

            // 更新 bucket last（记录值和时间戳）
            if let Some(last) = &boundary_values.last {
                for val in &last.string_values {
                    if let (Some(val_vec), Some(time_vec)) = (bucket_last_value.get_mut(&val.handle), bucket_last_time.get_mut(&val.handle)) {
                        val_vec[bucket_idx] = Some(String::from_utf8_lossy(&val.value).to_string());
                        time_vec[bucket_idx] = Some(val.time);
                    }
                }
                for val in &last.real_values {
                    if let (Some(val_vec), Some(time_vec)) = (bucket_last_value.get_mut(&val.handle), bucket_last_time.get_mut(&val.handle)) {
                        val_vec[bucket_idx] = Some(format!("{}", val.value));
                        time_vec[bucket_idx] = Some(val.time);
                    }
                }
            }
        }

        // 构建结果
        let mut result_map: HashMap<String, SignalWaveData> = HashMap::new();
        
        for info in &signal_infos {
            let mut signal_data = SignalWaveData::new(
                info.handle.get_index() as u32,
                info.width as u16,
                SignalValueType::Numeric,
            );

            // 添加 start value
            let start_value = pre_start_values.string_values.iter()
                .find(|v| v.handle == info.handle)
                .map(|v| String::from_utf8_lossy(&v.value).to_string())
                .or_else(|| {
                    pre_start_values.real_values.iter()
                        .find(|v| v.handle == info.handle)
                        .map(|v| format!("{}", v.value))
                })
                .unwrap_or_else(|| "X".to_string());

            signal_data.add_transition(Transition {
                time: u64::MAX, // 特殊时间戳表示 start value
                value: SignalValue::Numeric(start_value),
            });

            // 添加每个 bucket 的 first/last（使用实际的 transition 时间戳）
            if let (Some(first_val_vec), Some(first_time_vec), Some(last_val_vec), Some(last_time_vec)) = 
                (bucket_first_value.get(&info.handle), bucket_first_time.get(&info.handle), 
                 bucket_last_value.get(&info.handle), bucket_last_time.get(&info.handle)) {
                for bucket_idx in 0..num_buckets {
                    if let (Some(first_val), Some(first_time), Some(last_val), Some(last_time)) = 
                        (&first_val_vec[bucket_idx], &first_time_vec[bucket_idx], 
                         &last_val_vec[bucket_idx], &last_time_vec[bucket_idx]) {
                        // first（使用实际的 first transition 时间）
                        signal_data.add_transition(Transition {
                            time: *first_time,
                            value: SignalValue::Numeric(first_val.clone()),
                        });
                        
                        // last（如果不同于 first，使用实际的 last transition 时间）
                        if first_val != last_val || first_time != last_time {
                            signal_data.add_transition(Transition {
                                time: *last_time,
                                value: SignalValue::Numeric(last_val.clone()),
                            });
                        }
                    }
                }
            }

            result_map.insert(info.name.clone(), signal_data);
        }

        // 按原始请求顺序返回
        let ordered_results: Vec<SignalWaveData> = signal_names.iter()
            .filter_map(|name| result_map.get(name).cloned())
            .collect();

        Ok(ordered_results)
    })
    .await
    .map_err(|e| ServerError::Internal(format!("任务执行失败: {}", e)))?
}

/// 使用 fst-reader 批量读取多个 tiles（多 tile 版本）
/// 
/// 特点：
/// - 第一个 tile 使用 read_pre_start_values 获取 start value
/// - 后续 tile 使用前一个 tile 的 last value 作为 start value
/// - 信号 handle/mask 对所有 tile 公用
/// 
/// # 参数
/// - `wave_path`: FST 文件路径
/// - `signal_names`: 信号名称列表
/// - `lod`: LoD 级别
/// - `start_time`: 第一个 tile 的开始时间
/// - `tile_span`: 每个 tile 的时间跨度
/// - `num_tiles`: tile 数量
pub async fn read_signals_data_fst_reader_tiles(
    wave_path: &PathBuf,
    signal_names: &[String],
    lod: LodLevel,
    start_time: u64,
    tile_span: u64,
    num_tiles: usize,
) -> Result<Vec<Vec<SignalWaveData>>> {
    // structural mirror of the fstapi tiles pipeline
    // (read_signals_data_tiles_fstapi + split_signals_to_tiles_cached):
    // one pass over the requested window collecting each signal's
    // transitions (plus the last transition before the window, for
    // start values), then split per tile from memory. Start values
    // are NOT taken from read_pre_start_values: with more than one
    // included signal that query can stop scanning early and
    // return stale values. Signal ids are the 1-based FST handles,
    // as fstapi reports them.
    let path = wave_path.clone();
    let signal_names: Vec<String> = signal_names.to_vec();

    tokio::task::spawn_blocking(move || {
        let file = File::open(&path)
            .map_err(|e| ServerError::Internal(format!("无法打开 FST 文件: {}", e)))?;
        let buf_reader = BufReader::new(file);
        let mut reader = FstReader::open(buf_reader)
            .map_err(|e| ServerError::Internal(format!("无法读取 FST 文件: {:?}", e)))?;

        // 查找所有信号（精确全路径匹配，缺失即 SignalNotFound）
        let signal_infos = find_signals(&mut reader, &signal_names)?;

        let handles: Vec<FstSignalHandle> = signal_infos.iter()
            .map(|info| info.handle.clone())
            .collect();

        let bucket_size = lod.bucket_size() as u64;
        let num_buckets = (tile_span / bucket_size) as usize;
        let config = LodConfig::default();

        // 整个请求窗口: [first_aligned_start, last_tile_end)
        let first_aligned_start = (start_time / bucket_size) * bucket_size;
        let last_tile_start = start_time + tile_span * (num_tiles as u64).saturating_sub(1);
        let last_aligned_start = (last_tile_start / bucket_size) * bucket_size;
        let tiles_end = last_aligned_start + num_buckets as u64 * bucket_size;

        // 一次读取窗口内的全部 transitions; 窗口之前的只保留每个
        // 信号的最后一个（用于 start value 的回退扫描）
        let mut full_map: HashMap<FstSignalHandle, SignalWaveData> = HashMap::new();
        for info in &signal_infos {
            full_map.insert(
                info.handle.clone(),
                SignalWaveData::new(
                    info.handle.get_index() as u32 + 1,
                    info.width as u16,
                    SignalValueType::Numeric,
                ),
            );
        }
        if tiles_end > 0 {
            let range_filter = FstFilter {
                start: 0,
                end: Some(tiles_end - 1),
                include: Some(handles.clone()),
            };
            reader.read_signals_in_range(&range_filter, |time, handle, value| {
                if let Some(signal_data) = full_map.get_mut(&handle) {
                    if time < first_aligned_start {
                        // 窗口前: 只保留最后一个 transition
                        signal_data.transitions.clear();
                    }
                    let value_str = match value {
                        FstSignalValue::String(bytes) => String::from_utf8_lossy(bytes).to_string(),
                        FstSignalValue::Real(v) => format!("{}", v),
                    };
                    signal_data.add_transition(Transition {
                        time,
                        value: SignalValue::Numeric(value_str),
                    });
                }
            }).map_err(|e| ServerError::Internal(format!("读取信号数据失败: {:?}", e)))?;
        }

        let mut tiles_result: Vec<Vec<SignalWaveData>> = Vec::with_capacity(num_tiles);

        // 处理每个 tile（与 split_signals_to_tiles_cached 相同）
        for tile_idx in 0..num_tiles {
            let tile_start = start_time + tile_span * tile_idx as u64;
            let aligned_start = (tile_start / bucket_size) * bucket_size;
            let tile_end = aligned_start + num_buckets as u64 * bucket_size;

            let mut tile_signals: Vec<SignalWaveData> = Vec::with_capacity(signal_names.len());

            for name in &signal_names {
                let info = signal_infos.iter().find(|i| &i.name == name)
                    .expect("find_signals 已保证所有请求信号都存在");
                let full_data = full_map.get(&info.handle)
                    .expect("full_map 已为每个信号建条目");

                // 提取时间范围内的 transitions
                let mut tile_signal = SignalWaveData::new(
                    full_data.handle, full_data.width, full_data.value_type);
                for trans in &full_data.transitions {
                    if trans.time >= aligned_start && trans.time <= tile_end.saturating_sub(1) {
                        tile_signal.add_transition(trans.clone());
                    }
                }

                // Start Value: tile_start 之前（含）的最后一个值
                let start_value = if full_data.transitions.is_empty() {
                    if full_data.width == 1 {
                        SignalValue::Numeric("X".to_string())
                    } else {
                        SignalValue::Numeric(format!("b{}", "X".repeat(full_data.width as usize)))
                    }
                } else {
                    let mut last_value = None;
                    for trans in &full_data.transitions {
                        if trans.time <= tile_start {
                            last_value = Some(trans.value.clone());
                        } else {
                            break;
                        }
                    }
                    last_value.unwrap_or_else(|| {
                        if full_data.width == 1 {
                            SignalValue::Numeric("X".to_string())
                        } else {
                            SignalValue::Numeric(format!("b{}", "X".repeat(full_data.width as usize)))
                        }
                    })
                };

                // 生成 LoD 数据（与 fstapi 共用 LodPyramidGenerator）
                let mut lod_data = LodPyramidGenerator::new(config.clone())
                    .generate_level_with_range(&tile_signal, lod, aligned_start, tile_end);

                // 添加 Start Value
                lod_data.transitions.insert(0, Transition {
                    time: ChunkSerializer::BOUNDARY_TIME_START,
                    value: start_value,
                });

                tile_signals.push(lod_data);
            }

            tiles_result.push(tile_signals);
        }

        Ok(tiles_result)
    })
    .await
    .map_err(|e| ServerError::Internal(format!("任务执行失败: {}", e)))?
}

fn find_signals(
    reader: &mut FstReader<BufReader<File>>,
    signal_names: &[String],
) -> Result<Vec<SignalInfo>> {
    // scope-tracked exact matching: build each var's full dotted
    // path the same way list_signals_fst_reader names signals and require an
    // exact match, mirroring the fstapi backend. Any requested name
    // that does not resolve is a SignalNotFound error, also like
    // fstapi — never a silent empty/partial result.
    let mut signal_infos: Vec<SignalInfo> = Vec::new();
    let mut scope_stack: Vec<String> = Vec::new();

    reader.read_hierarchy(|entry| {
        match entry {
            FstHierarchyEntry::Scope { tpe, name, .. } => {
                scope_stack.push(name.to_string()); // all scopes extend the path, as fstapi names them
            }
            FstHierarchyEntry::UpScope => {
                scope_stack.pop();
            }
            FstHierarchyEntry::Var {
                name,
                handle,
                length,
                ..
            } => {
                let full_name = if scope_stack.is_empty() {
                    name.to_string()
                } else {
                    format!("{}.{}", scope_stack.join("."), name)
                };
                if signal_names.iter().any(|req| req == &full_name) {
                    signal_infos.push(SignalInfo {
                        name: full_name,
                        handle: FstSignalHandle::from_index(handle.get_index()),
                        width: length,
                    });
                }
            }
            _ => {}
        }
    }).map_err(|e| ServerError::Internal(format!("读取层次结构失败: {:?}", e)))?;

    let missing: Vec<&String> = signal_names
        .iter()
        .filter(|req| !signal_infos.iter().any(|info| &info.name == *req))
        .collect();
    if !missing.is_empty() {
        return Err(ServerError::SignalNotFound(format!("未找到信号: {:?}", missing)));
    }

    Ok(signal_infos)
}
