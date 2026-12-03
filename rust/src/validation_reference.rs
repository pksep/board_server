use super::*;
use serde_json::json;

// boards/dto/board-members.spec.ts. Both endpoints use the same member validator.
macro_rules! member_contract {
    ($module:ident, $required:expr) => {mod $module {
        use super::*;
        fn check(input: Option<Value>) -> Result<Option<Vec<i32>>,Violation>{
            let mut body=json!({"title":"Board"});
            if let Some(value)=input {body["membersIds"]=value;}
            title(&body,$required,false)?;
            board_members(body.get("membersIds"))
        }
        #[test] fn omitted(){assert_eq!(check(None).unwrap(),None)}
        #[test] fn empty(){assert_eq!(check(Some(json!([]))).unwrap(),Some(vec![]))}
        #[test] fn unique_positive(){assert_eq!(check(Some(json!([1,2]))).unwrap(),Some(vec![1,2]))}
        macro_rules! invalid{($name:ident,$value:expr)=>{#[test] fn $name(){assert_eq!(check(Some($value)).unwrap_err().field,"membersIds")}}}
        invalid!(null,json!(null));
        invalid!(string,json!("1"));
        invalid!(duplicate,json!([1,1]));
        invalid!(zero,json!([0]));
        invalid!(negative,json!([-1]));
        invalid!(fraction,json!([1.5]));
        invalid!(numeric_string,json!(["1"]));
    }}
}
member_contract!(create_board_members, true);
member_contract!(update_board_members, false);

// boards/dto/title-length.spec.ts
macro_rules! title_contract {
    ($module:ident,$required:expr,$task:expr)=>{mod $module{
        use super::*;
        #[test] fn accepts_255(){
            let body=json!({"title":"a".repeat(255)});
            assert_eq!(title(&body,$required,$task).unwrap(),body["title"].as_str());
        }
        #[test] fn rejects_256_with_max_length(){
            let body=json!({"title":"a".repeat(256)});
            let error=title(&body,$required,$task).unwrap_err();
            assert_eq!((error.field,error.constraint),("title","maxLength"));
            assert!(!error.message.is_empty());
        }
    }}
}
title_contract!(create_board_title, true, false);
title_contract!(update_board_title, false, false);
title_contract!(create_task_title, true, true);
title_contract!(update_task_title, false, true);

// tasks/dto/update-task.dto.spec.ts
#[test]
fn detach_parent() {
    assert_eq!(parent_task(&Value::Null).unwrap(), &Value::Null)
}
#[test]
fn assign_parent() {
    assert_eq!(parent_task(&json!(42)).unwrap(), &json!(42))
}
#[test]
fn reject_nonpositive_parent() {
    let error = parent_task(&json!(0)).unwrap_err();
    assert_eq!((error.field, error.constraint), ("parentTaskId", "min"));
    assert!(!error.message.is_empty());
}
