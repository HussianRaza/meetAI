use anyhow::Result;
use serde::Serialize;
use sqlx::{Row, SqlitePool};

// ── Types ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct MeetingRow {
    pub id: String,
    pub title: String,
    pub platform: Option<String>,
    pub status: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub duration_ms: Option<i64>,
    pub segment_count: i64,
}

#[derive(Debug, Serialize)]
pub struct SourceMeeting {
    pub id: String,
    pub title: String,
    pub started_at: i64,
}

#[derive(Debug, Serialize)]
pub struct ChatResponse {
    pub answer: String,
    pub sources: Vec<SourceMeeting>,
}

// ── Queries ───────────────────────────────────────────────────────────────────

pub async fn list_meetings(pool: &SqlitePool) -> Result<Vec<MeetingRow>> {
    let rows = sqlx::query_as::<
        _,
        (
            String,
            String,
            Option<String>,
            String,
            i64,
            Option<i64>,
            Option<i64>,
            i64,
        ),
    >(
        "SELECT m.id, m.title, m.platform, m.status, m.started_at, m.ended_at, m.duration_ms, \
         COUNT(ts.id) as segment_count \
         FROM meetings m \
         LEFT JOIN transcript_segments ts ON ts.meeting_id = m.id \
         GROUP BY m.id \
         ORDER BY m.started_at DESC \
         LIMIT 200",
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(
            |(id, title, platform, status, started_at, ended_at, duration_ms, segment_count)| {
                MeetingRow {
                    id,
                    title,
                    platform,
                    status,
                    started_at,
                    ended_at,
                    duration_ms,
                    segment_count,
                }
            },
        )
        .collect())
}

/// Search meetings by title or transcript content (LIKE).
pub async fn search_meetings(pool: &SqlitePool, query: &str) -> Result<Vec<MeetingRow>> {
    if query.trim().is_empty() {
        return list_meetings(pool).await;
    }

    let pattern = format!("%{}%", query);
    let rows = sqlx::query_as::<
        _,
        (
            String,
            String,
            Option<String>,
            String,
            i64,
            Option<i64>,
            Option<i64>,
            i64,
        ),
    >(
        "SELECT m.id, m.title, m.platform, m.status, m.started_at, m.ended_at, m.duration_ms, \
         COUNT(ts.id) as segment_count \
         FROM meetings m \
         LEFT JOIN transcript_segments ts ON ts.meeting_id = m.id \
         WHERE m.title LIKE ? \
            OR ts.text LIKE ? \
         GROUP BY m.id \
         ORDER BY m.started_at DESC \
         LIMIT 100",
    )
    .bind(&pattern)
    .bind(&pattern)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(
            |(id, title, platform, status, started_at, ended_at, duration_ms, segment_count)| {
                MeetingRow {
                    id,
                    title,
                    platform,
                    status,
                    started_at,
                    ended_at,
                    duration_ms,
                    segment_count,
                }
            },
        )
        .collect())
}

/// Gather relevant transcript segments for a chat question.
/// Returns (context_string, source_meetings).
pub async fn build_chat_context(
    pool: &SqlitePool,
    model: &crate::kb::embed::EmbedModel,
    question: &str,
) -> Result<(String, Vec<SourceMeeting>)> {
    if question.trim().is_empty() {
        return Ok((String::new(), vec![]));
    }

    let mut context_parts = Vec::new();
    let mut seen_meetings = Vec::new();

    // 1. Always load the most recent meeting (completed or processing)
    let recent_meeting: Option<(String, String, i64)> = sqlx::query_as(
        "SELECT id, title, started_at FROM meetings WHERE status != 'recording' ORDER BY started_at DESC LIMIT 1"
    )
    .fetch_optional(pool)
    .await
    .unwrap_or(None);

    let mut recent_meeting_id = None;

    if let Some((m_id, m_title, m_started_at)) = recent_meeting {
        recent_meeting_id = Some(m_id.clone());
        
        // Fetch up to 150 transcript segments for the last meeting
        let segs: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT source, text, start_ms FROM transcript_segments WHERE meeting_id=? ORDER BY start_ms LIMIT 150"
        )
        .bind(&m_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default();

        if !segs.is_empty() {
            let date = format_ts(m_started_at);
            context_parts.push(format!("\n[Most Recent Meeting: {} — {}]", m_title, date));
            for (source, text, start_ms) in segs {
                let speaker = if source == "you" { "You" } else { "Speaker" };
                let s = start_ms / 1000;
                context_parts.push(format!("[{}:{:02}] {speaker}: {text}", s / 60, s % 60));
            }
            
            seen_meetings.push(SourceMeeting {
                id: m_id.clone(),
                title: m_title.clone(),
                started_at: m_started_at,
            });
        }
    }

    // 2. Perform RAG (semantic search) to fetch other relevant chunks
    let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM meeting_chunks WHERE embedding IS NOT NULL")
        .fetch_one(pool)
        .await
        .unwrap_or((0,));

    let mut scored_chunks_exist = false;

    if count.0 > 0 {
        // Embed the query
        let q_vecs = match crate::kb::embed::embed(model, vec![question.to_string()]).await {
            Ok(vecs) => vecs,
            Err(e) => {
                eprintln!("[chat] embed query error: {e}");
                // If embedding fails, we still have the last meeting's transcript in context_parts.
                // We can also run the LIKE search for fallback.
                let (fallback_context, fallback_sources) = fallback_like_search(pool, question, recent_meeting_id.as_deref()).await.unwrap_or((String::new(), vec![]));
                if !fallback_context.is_empty() {
                    context_parts.push("\n[Other Relevant Excerpts (Fallback Keyword Search)]".to_string());
                    context_parts.push(fallback_context);
                    for src in fallback_sources {
                        if !seen_meetings.iter().any(|m| m.id == src.id) {
                            seen_meetings.push(src);
                        }
                    }
                }
                return Ok((context_parts.join("\n"), seen_meetings));
            }
        };
        let q_emb = &q_vecs[0];

        // Load all meeting chunks
        let rows = sqlx::query(
            "SELECT c.id, c.meeting_id, m.title, c.text, c.start_ms, m.started_at, c.embedding \
             FROM meeting_chunks c \
             JOIN meetings m ON m.id = c.meeting_id \
             WHERE c.embedding IS NOT NULL"
        )
        .fetch_all(pool)
        .await?;

        struct ScoredChunk {
            meeting_id: String,
            title: String,
            text: String,
            start_ms: Option<i64>,
            started_at: i64,
            score: f32,
        }

        let mut scored = Vec::new();
        for row in rows {
            let blob: Vec<u8> = row.get("embedding");
            if blob.is_empty() {
                continue;
            }
            let chunk_emb = crate::kb::embed::bytes_to_embedding(&blob);
            let score = cosine(q_emb, &chunk_emb);
            
            // Receptive threshold (0.10)
            if score >= 0.10 {
                let m_id: String = row.get("meeting_id");
                // Skip if this chunk belongs to the most recent meeting (already fully included)
                if let Some(ref ref_id) = recent_meeting_id {
                    if &m_id == ref_id {
                        continue;
                    }
                }
                scored.push(ScoredChunk {
                    meeting_id: m_id,
                    title: row.get("title"),
                    text: row.get("text"),
                    start_ms: row.get("start_ms"),
                    started_at: row.get("started_at"),
                    score,
                });
            }
        }

        scored.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap());
        scored.truncate(15); // Top 15 chunks from other meetings

        if !scored.is_empty() {
            scored_chunks_exist = true;
            // Sort by meeting and start_ms for chronological layout
            scored.sort_by(|a, b| {
                let m_cmp = a.meeting_id.cmp(&b.meeting_id);
                if m_cmp == std::cmp::Ordering::Equal {
                    let a_ms = a.start_ms.unwrap_or(0);
                    let b_ms = b.start_ms.unwrap_or(0);
                    a_ms.cmp(&b_ms)
                } else {
                    m_cmp
                }
            });

            context_parts.push("\n[Other Relevant Excerpts (RAG Search)]".to_string());
            let mut current_meeting_id = String::new();

            for chunk in scored {
                if chunk.meeting_id != current_meeting_id {
                    let date = format_ts(chunk.started_at);
                    context_parts.push(format!("\n[Meeting: {} — {}]", chunk.title, date));
                    current_meeting_id = chunk.meeting_id.clone();

                    if !seen_meetings.iter().any(|m: &SourceMeeting| m.id == chunk.meeting_id) {
                        seen_meetings.push(SourceMeeting {
                            id: chunk.meeting_id.clone(),
                            title: chunk.title.clone(),
                            started_at: chunk.started_at,
                        });
                    }
                }
                
                let ts_fmt = if let Some(ms) = chunk.start_ms {
                    let s = ms / 1000;
                    format!("{}:{:02}", s / 60, s % 60)
                } else {
                    "--:--".to_string()
                };

                context_parts.push(format!("[{ts_fmt}] {}", chunk.text));
            }
        }
    }

    // If RAG search didn't find any scored chunks from other meetings, fall back to keyword search
    if !scored_chunks_exist {
        let (fallback_context, fallback_sources) = fallback_like_search(pool, question, recent_meeting_id.as_deref()).await.unwrap_or((String::new(), vec![]));
        if !fallback_context.is_empty() {
            context_parts.push("\n[Other Relevant Excerpts (Keyword Search)]".to_string());
            context_parts.push(fallback_context);
            for src in fallback_sources {
                if !seen_meetings.iter().any(|m| m.id == src.id) {
                    seen_meetings.push(src);
                }
            }
        }
    }

    Ok((context_parts.join("\n"), seen_meetings))
}

async fn fallback_like_search(
    pool: &SqlitePool,
    question: &str,
    exclude_meeting_id: Option<&str>,
) -> Result<(String, Vec<SourceMeeting>)> {
    let pattern = format!("%{}%", question.trim());

    // Find relevant segments — search title + transcript text, optionally excluding one meeting
    let rows: Vec<(String, String, String, String, i64, i64)> = if let Some(ex_id) = exclude_meeting_id {
        sqlx::query_as(
            "SELECT m.id, m.title, ts.source, ts.text, ts.start_ms, m.started_at \
             FROM transcript_segments ts \
             JOIN meetings m ON m.id = ts.meeting_id \
             WHERE m.status != 'recording' AND m.id != ? \
               AND (ts.text LIKE ? OR m.title LIKE ?) \
             ORDER BY m.started_at DESC, ts.start_ms ASC \
             LIMIT 30",
        )
        .bind(ex_id)
        .bind(&pattern)
        .bind(&pattern)
        .fetch_all(pool)
        .await?
    } else {
        sqlx::query_as(
            "SELECT m.id, m.title, ts.source, ts.text, ts.start_ms, m.started_at \
             FROM transcript_segments ts \
             JOIN meetings m ON m.id = ts.meeting_id \
             WHERE m.status != 'recording' \
               AND (ts.text LIKE ? OR m.title LIKE ?) \
             ORDER BY m.started_at DESC, ts.start_ms ASC \
             LIMIT 30",
        )
        .bind(&pattern)
        .bind(&pattern)
        .fetch_all(pool)
        .await?
    };

    if rows.is_empty() {
        if exclude_meeting_id.is_none() {
            // Fallback: load the transcript segments from the most recent completed/processed meeting
            let recent: Option<(String, String, i64)> = sqlx::query_as(
                "SELECT id, title, started_at FROM meetings WHERE status != 'recording' ORDER BY started_at DESC LIMIT 1"
            )
            .fetch_optional(pool)
            .await
            .unwrap_or(None);

            if let Some((m_id, m_title, m_started_at)) = recent {
                let segs: Vec<(String, String, i64)> = sqlx::query_as(
                    "SELECT source, text, start_ms FROM transcript_segments WHERE meeting_id=? ORDER BY start_ms LIMIT 50"
                )
                .bind(&m_id)
                .fetch_all(pool)
                .await
                .unwrap_or_default();

                if !segs.is_empty() {
                    let date = format_ts(m_started_at);
                    let mut context_parts = vec![format!("\n[Meeting: {} — {}]", m_title, date)];
                    for (source, text, start_ms) in segs {
                        let speaker = if source == "you" { "You" } else { "Speaker" };
                        let s = start_ms / 1000;
                        context_parts.push(format!("[{}:{:02}] {speaker}: {text}", s / 60, s % 60));
                    }
                    let seen_meetings = vec![SourceMeeting {
                        id: m_id,
                        title: m_title,
                        started_at: m_started_at,
                    }];
                    return Ok((context_parts.join("\n"), seen_meetings));
                }
            }
        }
        return Ok((String::new(), vec![]));
    }

    // Build context string, de-duplicate source meetings
    let mut context_parts: Vec<String> = Vec::new();
    let mut seen_meetings: Vec<SourceMeeting> = Vec::new();
    let mut current_meeting_id = String::new();

    for (meeting_id, title, source, text, start_ms, started_at) in &rows {
        if meeting_id != &current_meeting_id {
            let date = format_ts(*started_at);
            context_parts.push(format!("\n[Meeting: {title} — {date}]"));
            current_meeting_id = meeting_id.clone();

            if !seen_meetings.iter().any(|m| m.id == *meeting_id) {
                seen_meetings.push(SourceMeeting {
                    id: meeting_id.clone(),
                    title: title.clone(),
                    started_at: *started_at,
                });
            }
        }
        let speaker = if source == "you" { "You" } else { "Speaker" };
        let ts_sec = start_ms / 1000;
        let ts_fmt = format!("{}:{:02}", ts_sec / 60, ts_sec % 60);
        context_parts.push(format!("[{ts_fmt}] {speaker}: {text}"));
    }

    let context = context_parts.join("\n");
    Ok((context, seen_meetings))
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na * nb)
    }
}

// ── Post-meeting detail ───────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct SummaryData {
    pub overview: String,
    pub decisions: Vec<String>,
    pub topics: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ActionItemData {
    pub id: i64,
    pub text: String,
    pub assignee: Option<String>,
    pub due_date: Option<String>,
    pub done: bool,
}

#[derive(Debug, Serialize)]
pub struct SegmentData {
    pub source: String,
    pub speaker_name: Option<String>,
    pub text: String,
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, Serialize)]
pub struct JobData {
    pub kind: String,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MeetingDetail {
    pub id: String,
    pub title: String,
    pub status: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub duration_ms: Option<i64>,
    pub notes: Option<String>,
    pub summary: Option<SummaryData>,
    pub action_items: Vec<ActionItemData>,
    pub segments: Vec<SegmentData>,
    pub jobs: Vec<JobData>,
}

pub async fn get_meeting(pool: &SqlitePool, meeting_id: &str) -> Result<MeetingDetail> {
    // Core meeting row
    let (id, title, status, started_at, ended_at, duration_ms, notes): (
        String, String, String, i64, Option<i64>, Option<i64>, Option<String>,
    ) = sqlx::query_as(
        "SELECT id, title, status, started_at, ended_at, duration_ms, notes \
         FROM meetings WHERE id=?",
    )
    .bind(meeting_id)
    .fetch_one(pool)
    .await?;

    // Summary
    let summary_row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT overview, decisions, topics FROM summaries WHERE meeting_id=?",
    )
    .bind(meeting_id)
    .fetch_optional(pool)
    .await?;

    let summary = summary_row.map(|(overview, decisions_json, topics_json)| {
        let decisions: Vec<String> = serde_json::from_str(&decisions_json).unwrap_or_default();
        let topics: Vec<String> = serde_json::from_str(&topics_json).unwrap_or_default();
        SummaryData { overview, decisions, topics }
    });

    // Action items
    let ai_rows: Vec<(i64, String, Option<String>, Option<String>, i64)> = sqlx::query_as(
        "SELECT id, text, assignee, due_date, done FROM action_items WHERE meeting_id=? ORDER BY id",
    )
    .bind(meeting_id)
    .fetch_all(pool)
    .await?;

    let action_items = ai_rows
        .into_iter()
        .map(|(id, text, assignee, due_date, done)| ActionItemData {
            id,
            text,
            assignee,
            due_date,
            done: done != 0,
        })
        .collect();

    // Transcript segments
    let seg_rows: Vec<(String, Option<String>, String, i64, i64)> = sqlx::query_as(
        "SELECT source, speaker_name, text, start_ms, end_ms \
         FROM transcript_segments WHERE meeting_id=? ORDER BY start_ms",
    )
    .bind(meeting_id)
    .fetch_all(pool)
    .await?;

    let segments = seg_rows
        .into_iter()
        .map(|(source, speaker_name, text, start_ms, end_ms)| SegmentData {
            source,
            speaker_name,
            text,
            start_ms,
            end_ms,
        })
        .collect();

    // Jobs
    let job_rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT kind, status, error FROM jobs WHERE meeting_id=? ORDER BY created_at",
    )
    .bind(meeting_id)
    .fetch_all(pool)
    .await?;

    let jobs = job_rows
        .into_iter()
        .map(|(kind, status, error)| JobData { kind, status, error })
        .collect();

    Ok(MeetingDetail {
        id,
        title,
        status,
        started_at,
        ended_at,
        duration_ms,
        notes,
        summary,
        action_items,
        segments,
        jobs,
    })
}

pub async fn toggle_action_item(pool: &SqlitePool, id: i64, done: bool) -> Result<()> {
    sqlx::query("UPDATE action_items SET done=? WHERE id=?")
        .bind(if done { 1i64 } else { 0i64 })
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn save_notes(pool: &SqlitePool, meeting_id: &str, notes: &str) -> Result<()> {
    sqlx::query("UPDATE meetings SET notes=? WHERE id=?")
        .bind(notes)
        .bind(meeting_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn export_markdown(pool: &SqlitePool, meeting_id: &str) -> Result<String> {
    let detail = get_meeting(pool, meeting_id).await?;

    let date_str = format_ts(detail.started_at);
    let duration_str = detail.duration_ms.map(|ms| {
        let s = ms / 1000;
        let m = s / 60;
        let h = m / 60;
        if h > 0 { format!("{h}h {m}m") } else { format!("{m}m {s}s", s = s % 60) }
    }).unwrap_or_else(|| "—".to_string());

    let word_count: usize = detail
        .segments
        .iter()
        .map(|s| s.text.split_whitespace().count())
        .sum();

    let mut md = format!(
        "---\ncreated: {date_str}\ntype: meeting\napp: MeetAI\nduration: {duration_str}\nwords: {word_count}\n---\n\n# {}\n\n",
        detail.title
    );

    if let Some(ref s) = detail.summary {
        md.push_str(&format!("## Overview\n{}\n\n", s.overview));

        if !s.decisions.is_empty() {
            md.push_str("## Key Decisions\n");
            for d in &s.decisions {
                md.push_str(&format!("- {d}\n"));
            }
            md.push('\n');
        }

        if !detail.action_items.is_empty() {
            md.push_str("## Action Items\n");
            for a in &detail.action_items {
                let check = if a.done { "[x]" } else { "[ ]" };
                let assignee = a.assignee.as_deref().map(|n| format!(" ({n})")).unwrap_or_default();
                md.push_str(&format!("- {check} {}{assignee}\n", a.text));
            }
            md.push('\n');
        }

        if !s.topics.is_empty() {
            md.push_str("## Topics\n");
            for t in &s.topics {
                md.push_str(&format!("- {t}\n"));
            }
            md.push('\n');
        }
    }

    if !detail.segments.is_empty() {
        md.push_str("## Transcript\n\n");
        for seg in &detail.segments {
            let speaker = seg.speaker_name.as_deref().unwrap_or(
                if seg.source == "you" { "You" } else { "Speaker" }
            );
            let s = seg.start_ms / 1000;
            md.push_str(&format!(
                "**{speaker}** [{}:{:02}]  \n{}\n\n",
                s / 60, s % 60, seg.text
            ));
        }
    }

    Ok(md)
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn format_ts(ms: i64) -> String {
    // UTC date from Unix ms timestamp.
    let secs = ms / 1000;
    let (year, month, day) = days_to_ymd(secs.div_euclid(86_400));
    format!("{year}-{month:02}-{day:02}")
}

/// Convert days-since-Unix-epoch to (year, month, day) — Gregorian.
/// Algorithm: http://howardhinnant.github.io/date_algorithms.html
fn days_to_ymd(days: i64) -> (i64, u8, u8) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u8, d as u8)
}
