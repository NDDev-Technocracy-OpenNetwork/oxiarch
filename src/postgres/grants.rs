use std::collections::BTreeMap;

use sqlparser::ast::{
    Grant, GrantObjects, Grantee, GranteeName, GranteesType, ObjectName, Privileges,
};

use crate::config::{GrantConfig, RoomConfig};

use super::{identifier, name_parts, qualified_name};

pub(super) struct Grants<'a> {
    owners: BTreeMap<&'a str, &'a str>,
    config: &'a GrantConfig,
}

impl<'a> Grants<'a> {
    pub(super) fn new(config: &'a GrantConfig, rooms: &'a [RoomConfig]) -> Self {
        let mut owners: BTreeMap<_, _> = rooms
            .iter()
            .map(|room| (room.schema.as_str(), room.role.as_str()))
            .collect();
        owners.extend(
            config
                .owners
                .iter()
                .map(|(schema, owner)| (schema.as_str(), owner.as_str())),
        );
        Self { owners, config }
    }

    pub(super) fn violations(&self, grant: &Grant) -> Vec<String> {
        let Some(objects) = &grant.objects else {
            return vec!["role membership grants must be kept outside guarded migrations".into()];
        };
        let (objects, kind): (Vec<&ObjectName>, _) = match objects {
            GrantObjects::Tables(names) | GrantObjects::Views(names) => {
                (names.iter().collect(), Kind::Relation)
            }
            GrantObjects::Sequences(names) => (names.iter().collect(), Kind::Other),
            GrantObjects::Schemas(names) => (names.iter().collect(), Kind::Schema),
            GrantObjects::Procedures(names)
            | GrantObjects::Functions(names)
            | GrantObjects::Routines(names) => (
                names.iter().map(|function| &function.name).collect(),
                Kind::Other,
            ),
            _ => {
                return vec!["GRANT must name explicit schema-qualified objects or schemas".into()];
            }
        };
        let mut violations = Vec::new();
        let grantees = grant
            .grantees
            .iter()
            .filter_map(|grantee| {
                let role = explicit_role(grantee);
                if role.is_none() {
                    violations.push(format!(
                        "GRANT must name an explicit role. Remove {grantee}."
                    ));
                }
                role
            })
            .collect::<Vec<_>>();

        for object in objects {
            let (schema, name) = match kind {
                Kind::Schema => match name_parts(object).as_deref() {
                    Some([schema]) => (schema.clone(), String::new()),
                    _ => {
                        violations.push(format!(
                            "GRANT must name a single schema identifier, found {object}"
                        ));
                        continue;
                    }
                },
                Kind::Other | Kind::Relation => match qualified_name(object) {
                    Some(qualified) => qualified,
                    None => {
                        violations.push(format!("GRANT must schema-qualify {object}"));
                        continue;
                    }
                },
            };
            let Some(owner) = self.owners.get(schema.as_str()) else {
                violations.push(format!(
                    "configure an owning role for GRANT on schema {schema:?}"
                ));
                continue;
            };
            for role in &grantees {
                if role != owner
                    && !(kind == Kind::Relation && self.exception(grant, &schema, &name, role))
                {
                    violations.push(format!(
                        "GRANT on {object} may go only to owning role {owner:?}, found {role:?}"
                    ));
                }
            }
        }
        violations
    }

    fn exception(&self, grant: &Grant, schema: &str, object: &str, role: &str) -> bool {
        let Privileges::Actions(actions) = &grant.privileges else {
            return false;
        };
        !grant.with_grant_option
            && !actions.is_empty()
            && self.config.shared_exceptions.iter().any(|exception| {
                exception.schema == schema
                    && exception.object == object
                    && exception.includes_role(role)
                    && actions.iter().all(|action| {
                        let text = action.to_string();
                        let privilege = text.split_ascii_whitespace().next().unwrap_or_default();
                        exception
                            .privileges
                            .iter()
                            .any(|allowed| allowed.eq_ignore_ascii_case(privilege))
                    })
            })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Schema,
    Relation,
    Other,
}

fn explicit_role(grantee: &Grantee) -> Option<String> {
    if grantee.grantee_type == GranteesType::Public {
        return None;
    }
    let Some(GranteeName::ObjectName(ObjectName(parts))) = &grantee.name else {
        return None;
    };
    let [part] = parts.as_slice() else {
        return None;
    };
    let ident = part.as_ident()?;
    let role = identifier(ident);
    if ident.quote_style.is_none()
        && matches!(
            role.as_str(),
            "public" | "current_user" | "current_role" | "session_user"
        )
    {
        return None;
    }
    Some(role)
}

#[cfg(test)]
mod tests {
    use sqlparser::ast::Statement;
    use sqlparser::dialect::PostgreSqlDialect;

    use crate::Config;
    use crate::postgres::parser;

    use super::Grants;

    const BASE: &str = r#"
        [postgres.grants]
        enabled = true
        [postgres.grants.owners]
        shared = "owner"
        [[postgres.grants.shared_exceptions]]
        schema = "shared"
        object = "events"
        privileges = ["INSERT"]
    "#;

    #[test]
    fn shared_exception_roles_match_only_the_listed_grantees() {
        let config =
            Config::parse(&format!("{BASE}\nroles = [\"writer_one\", \"writer_two\"]")).unwrap();
        let postgres = config.postgres.unwrap();
        let grants = Grants::new(&postgres.grants, &[]);
        let dialect = PostgreSqlDialect {};
        let mut parser = parser(
            &dialect,
            "GRANT INSERT ON shared.events TO writer_one, writer_two, outsider;",
        )
        .unwrap();
        let statements = parser.parse_statements().unwrap();
        let [Statement::Grant(grant)] = statements.as_slice() else {
            panic!("{statements:?}");
        };
        let problems = grants.violations(grant);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("outsider"));

        let config = Config::parse(&format!("{BASE}\nrole = \"writer_one\"")).unwrap();
        let postgres = config.postgres.unwrap();
        let grants = Grants::new(&postgres.grants, &[]);
        assert_eq!(grants.violations(grant).len(), 2);
    }

    #[test]
    fn shared_exceptions_require_exactly_one_nonempty_role_form() {
        for roles in [
            "",
            "role = \"\"",
            "roles = []",
            "roles = [\"\"]",
            "role = \"writer\"\nroles = [\"other\"]",
            "role = \"writer\"\nroles = []",
        ] {
            assert!(
                Config::parse(&format!("{BASE}\n{roles}")).is_err(),
                "{roles:?}"
            );
        }
    }
}
