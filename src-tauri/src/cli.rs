//! 데스크톱과 같은 Vault·설치 엔진을 사용하는 로컬 명령.
use crate::commands::{linker, platform_skill_control, scanner};
use crate::{db, path_utils};
use serde_json::{json, Value};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::{
    fs,
    path::{Path, PathBuf},
};

const HELP: &str = "skillsctl list [--agent ID]\nskillsctl install SKILL --agent ID [--manual]\nskillsctl uninstall SKILL --agent ID\nskillsctl manual SKILL --agent claude-code\nskillsctl rescan\n옵션: 앞에 --db PATH를 붙이면 별도 DB 사용";

struct Args {
    path: PathBuf,
    cmd: String,
    skill: Option<String>,
    agent: Option<String>,
    manual: bool,
}

fn parse(mut argv: Vec<String>) -> Result<Args, String> {
    let mut path = path_utils::app_data_dir().join("db.sqlite");
    if argv.first().is_some_and(|s| s == "--db") {
        if argv.len() < 3 {
            return Err(HELP.into());
        }
        path = path_utils::expand_home_path(&argv.remove(1));
        argv.remove(0);
    }
    let mut iter = argv.into_iter();
    let cmd = iter.next().ok_or(HELP)?;
    let mut skill = None;
    let mut agent = None;
    let mut manual = false;
    for_arg(&mut iter, &mut skill, &mut agent, &mut manual)?;
    match cmd.as_str() {
        "list" if skill.is_none() && !manual => {}
        "rescan" if skill.is_none() && agent.is_none() && !manual => {}
        "install" if skill.is_some() && agent.is_some() => {}
        "uninstall" | "manual" if skill.is_some() && agent.is_some() && !manual => {}
        _ => return Err(HELP.into()),
    }
    Ok(Args {
        path,
        cmd,
        skill,
        agent,
        manual,
    })
}

fn for_arg(
    iter: &mut impl Iterator<Item = String>,
    skill: &mut Option<String>,
    agent: &mut Option<String>,
    manual: &mut bool,
) -> Result<(), String> {
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--agent" if agent.is_none() => {
                *agent = Some(iter.next().filter(|id| !id.starts_with('-')).ok_or(HELP)?);
            }
            "--manual" if !*manual => *manual = true,
            _ if !arg.starts_with('-') && skill.is_none() => *skill = Some(arg),
            _ => return Err(HELP.into()),
        }
    }
    Ok(())
}

fn existing_file(path: &Path) -> Result<PathBuf, String> {
    if !path.is_file() {
        return Err(
            "기존 skills-manage DB를 찾지 못했습니다. 데스크톱 앱에서 먼저 초기화하세요.".into(),
        );
    }
    path.canonicalize().map_err(|e| e.to_string())
}

pub async fn run(argv: Vec<String>) -> Result<String, String> {
    if argv.is_empty() || argv == ["--help"] || argv == ["-h"] {
        return Ok(HELP.into());
    }
    let args = parse(argv)?;
    let path = existing_file(&args.path)?;
    let read_only = args.cmd == "list";
    // 여러 CLI 프로세스의 파일·DB 변경 순서가 섞이지 않게 한다.
    let _lock = if read_only {
        None
    } else {
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("skillsctl.lock"))
            .map_err(|e| e.to_string())?;
        file.try_lock()
            .map_err(|_| "다른 스킬 변경 작업이 진행 중입니다. 잠시 뒤 다시 시도하세요.")?;
        Some(file)
    };
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .read_only(read_only),
        )
        .await
        .map_err(|e| e.to_string())?;
    let payload = execute(&pool, &args).await;
    pool.close().await;
    serde_json::to_string_pretty(&payload?).map_err(|e| e.to_string())
}

async fn execute(pool: &db::DbPool, args: &Args) -> Result<Value, String> {
    if args.cmd == "rescan" {
        scanner::scan_all_skills_impl(pool).await?;
        return Ok(json!({"status":"rescanned"}));
    }
    if args.cmd == "list" {
        let agents = db::get_all_agents(pool).await?;
        if args
            .agent
            .as_ref()
            .is_some_and(|id| !agents.iter().any(|a| &a.id == id))
        {
            return Err("설치 대상이 없습니다.".into());
        }
        let installs = db::get_all_skill_installations(pool).await?;
        let rows: Vec<_> = db::get_central_skills(pool)
            .await?
            .into_iter()
            .filter_map(|s| {
                let ids: Vec<_> = installs
                    .iter()
                    .filter(|i| i.skill_id == s.id && i.agent_id != "central")
                    .map(|i| i.agent_id.as_str())
                    .collect();
                (!args
                    .agent
                    .as_ref()
                    .is_some_and(|id| !ids.contains(&id.as_str())))
                .then(|| json!({"id":s.id,"name":s.name,"agents":ids}))
            })
            .collect();
        return Ok(json!({"skills":rows}));
    }
    let id = args.skill.as_deref().ok_or(HELP)?;
    let agent_id = args.agent.as_deref().ok_or(HELP)?;
    if id.is_empty() || agent_id == "central" {
        return Err("보관함은 플랫폼 설치 대상으로 사용할 수 없습니다.".into());
    }
    let agent = db::get_agent_by_id(pool, agent_id)
        .await?
        .ok_or("설치 대상이 없습니다.")?;
    let skill = db::get_skill_by_id(pool, id)
        .await?
        .filter(|s| s.is_central)
        .ok_or("중앙 보관함에 등록된 스킬만 관리합니다. 앱에서 먼저 보관함에 넣으세요.")?;
    let needs_manual = args.manual || args.cmd == "manual";
    if needs_manual && (agent_id != "claude-code" || skill.name != id) {
        return Err("수동 호출 설정은 이름과 ID가 같은 Claude Code 스킬만 지원합니다.".into());
    }
    let expected = Path::new(&agent.global_skills_dir).join(id);
    let existing = db::get_skill_installations(pool, id)
        .await?
        .into_iter()
        .find(|row| {
            row.agent_id == agent_id && Path::new(&row.installed_path).join("SKILL.md").is_file()
        });
    match args.cmd.as_str() {
        "uninstall" => {
            linker::uninstall_skill_from_agent_impl(pool, id, agent_id).await?;
        }
        "install" => {
            let installation = linker::install_skill_to_agent_auto_impl(pool, id, agent_id).await?;
            if needs_manual {
                if Path::new(&installation.symlink_path) != expected {
                    return Err(
                        "Claude 사용자 폴더에 직접 설치된 스킬만 설정할 수 있습니다.".into(),
                    );
                }
                if let Err(e) = platform_skill_control::set_claude_manual_only(&agent, &skill.name)
                {
                    if existing.is_none() {
                        linker::uninstall_skill_from_agent_impl(pool, id, agent_id)
                            .await
                            .map_err(|rollback| format!("{e}; 설치 되돌리기 실패: {rollback}"))?;
                    }
                    return Err(e);
                }
            }
        }
        "manual" => {
            let row = existing.ok_or("먼저 Claude Code에 이 스킬을 설치하세요.")?;
            if Path::new(&row.installed_path) != expected {
                return Err("Claude 사용자 폴더에 직접 설치된 스킬만 설정할 수 있습니다.".into());
            }
            platform_skill_control::set_claude_manual_only(&agent, &skill.name)?;
        }
        _ => return Err(HELP.into()),
    }
    Ok(json!({"status":"ok","action":args.cmd,"skill":id,"agent":agent_id,"manual":needs_manual}))
}
