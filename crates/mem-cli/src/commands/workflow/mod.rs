mod listing;
mod record;
mod scaffold;
mod show;
mod validate;

use super::*;

pub(crate) fn cmd_workflow(app: &App, command: WorkflowCommand) -> Result<()> {
    let command = match command {
        WorkflowCommand::New(args) => return scaffold::scaffold(args),
        WorkflowCommand::Validate(args) if args.file.is_some() => {
            return validate::validate_file(app, args);
        }
        command => command,
    };

    app.require_schema()?;
    let writes_store = matches!(&command, WorkflowCommand::Record(_));
    let conn = if writes_store {
        app.conn()?
    } else {
        app.read_conn()?
    };
    match command {
        WorkflowCommand::List(args) => listing::list(app, &conn, args),
        WorkflowCommand::Show(args) => show::show(app, &conn, args),
        WorkflowCommand::Find(args) => listing::find(app, &conn, args),
        WorkflowCommand::Record(args) => record::record(app, &conn, args),
        WorkflowCommand::Validate(args) => validate::validate_stored(app, &conn, args),
        WorkflowCommand::New(_) => unreachable!("workflow new handled before store access"),
    }
}
