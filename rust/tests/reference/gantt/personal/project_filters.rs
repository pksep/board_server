//! Additional scenarios from the recovered personal-task TypeScript integration suite.
use super::*;

reference_test!(
    accessible_active_columns_include_empty_ones_in_both_scopes,
    SETUP,
    |t| {
        t.sql(r#"INSERT INTO board_columns(board_id,title,"createdAt","updatedAt") VALUES (1,'Empty column',now(),now());
        INSERT INTO board_columns(board_id,title,"deletedAt","createdAt","updatedAt") VALUES(1,'Archived column',now(),now(),now());
        INSERT INTO boards(title,project_id,"deletedAt","createdAt","updatedAt") VALUES('Archived board',1,now(),now(),now());
        INSERT INTO board_columns(board_id,title,"createdAt","updatedAt") VALUES (2,'Column on archived board',now(),now())"#).await?;
        let opts = "includeColumnOptions=true&limit=1";
        let first = page(t, opts).await?;
        let choices = first["columnOptions"].as_array().unwrap();
        assert_eq!(choices.len(), 4);
        assert!(
            choices
                .iter()
                .any(|r| r["id"] == 1 && r["projectId"] == 1 && r["projectTitle"] == "Gantt QA")
        );
        assert!(choices.iter().any(|r| r["id"] == 4
            && r["title"] == "Empty column"
            && r["boardTitle"] == "First"
            && r["projectId"] == 1));
        assert!(choices.iter().all(|r| r["id"] != 5 && r["id"] != 6));
        for scope in ["created", "assigned"] {
            let empty = page(t, &format!("{opts}&scope={scope}&columnIds=4")).await?;
            assert_eq!(empty["items"], json!([]));
            assert_eq!(empty["total"], 0);
            assert_eq!(empty["columnOptions"], first["columnOptions"]);
        }
        assert!(
            page(t, &format!("{opts}&offset=1"))
                .await?
                .get("columnOptions")
                .is_none()
        );
        assert!(page(t, "limit=1").await?.get("columnOptions").is_none());
        assert_eq!(outsider(t, opts).await?["columnOptions"], json!([]));
    }
);

reference_test!(
    projects_and_assignees_intersect_with_scope_before_paging,
    SETUP,
    |t| {
        t.sql(r#"INSERT INTO projects(title,prefix,created_by_id,"createdAt","updatedAt") VALUES
            ('SECOND','SECOND',1,now(),now()),('PRIVATE','PRIVATE',2,now(),now());
        INSERT INTO boards(title,project_id,"createdAt","updatedAt") VALUES ('SECOND',2,now(),now()),('PRIVATE',3,now(),now());
        INSERT INTO board_columns(title,board_id,"createdAt","updatedAt") VALUES ('Shared name',2,now(),now()),('Shared name',3,now(),now());
        INSERT INTO tasks(title,task_number,column_id,created_by_id,due_date,"createdAt","updatedAt")
            SELECT 'Root in another project',1,c,1,'2026-12-09T12:00Z',now(),now() FROM generate_series(4,5)c;
        INSERT INTO task_assignees(task_id,user_id,"createdAt","updatedAt") VALUES(4,1,now(),now()),(5,1,now(),now())"#).await?;
        let q = "columnIds=1,2,4,5&search=root";
        let all = format!("{q}&projectIds=1,2,3&assigneeIds=1&assigneeIds=2");
        let first = page(t, &format!("{all}&limit=1")).await?;
        assert_eq!(first["total"], 3);
        let next = page(t, &format!("{all}&offset={}&limit=100", first["offset"])).await?;
        assert_eq!([task_ids(&first), task_ids(&next)].concat(), [1, 2, 4]);
        let assigned = page(t, &format!("{all}&scope=assigned")).await?;
        assert_eq!(task_ids(&assigned), [1, 4]);
        assert_eq!(counter_ids(t, &all).await?, json!([1, 2, 4]));
        assert_eq!(
            task_ids(
                &page(
                    t,
                    &format!("{q}&projectIds=1,2,3&assigneeIds=2&scope=assigned")
                )
                .await?
            ),
            [1]
        );
        let second = format!("{q}&projectIds=2&assigneeIds=1,2");
        assert_eq!(task_ids(&page(t, &second).await?), [4]);
        let past = page(t, &format!("{second}&offset=1")).await?;
        assert_eq!(past["items"], json!([]));
        assert_eq!(past["total"], 1);
        assert_eq!(past["hasMore"], false);
    }
);

reference_test!(invalid_project_and_assignee_lists, SETUP, |t| {
    for q in [
        "projectIds=1,invalid",
        "projectIds=1,0",
        "assigneeIds=1,-2",
        "assigneeIds=2147483648",
    ] {
        t.request(
            OWNER,
            Method::GET,
            &format!("/tasks/personal?{q}"),
            None,
            400,
        )
        .await?;
    }
});

reference_test!(
    production_delay_is_numeric_global_and_nulls_last,
    SETUP,
    |t| {
        t.sql(r#"INSERT INTO tasks(title,task_number,column_id,created_by_id,start_date,due_date,time_norm_minutes,"createdAt","updatedAt")
        SELECT 'Delay sort '||n,30+n,CASE WHEN n=5 THEN 3 ELSE 1 END,1,
            CASE WHEN n=2 THEN '2026-11-27T13:00Z' ELSE '2026-11-25T05:00Z' END::timestamptz,
            CASE WHEN n=2 THEN '2026-11-30T05:30Z' ELSE '2026-11-25T06:00Z' END::timestamptz,
            norm,now(),now() FROM (VALUES (0,30),(1,180),(2,120),(3,60),(4,NULL),(5,240),(6,180)) AS cases(n,norm) ORDER BY n"#).await?;
        let q = "sortBy=productionDelay&projectIds=1&search=Delay%20sort";
        let first = page(t, &format!("{q}&sortDirection=asc&limit=2")).await?;
        assert_eq!(first["total"], 7);
        assert_eq!(first["hasMore"], true);
        assert_eq!(first["offset"], 2);
        assert_eq!(task_ids(&first), [5, 10]);
        let second = page(t, &format!("{q}&offset={}&limit=5", first["offset"])).await?;
        assert_eq!(second["total"], 7);
        assert_eq!(second["hasMore"], false);
        assert_eq!(second["offset"], 7);
        assert_eq!(task_ids(&second), [6, 7, 4, 8, 9]);
        assert_eq!(
            task_ids(&page(t, &format!("{q}&sortDirection=desc")).await?),
            [4, 7, 6, 5, 10, 8, 9]
        );
        let past = page(t, &format!("{q}&offset=20")).await?;
        assert_eq!(past["total"], 7);
        assert_eq!(past["hasMore"], false);
        assert_eq!(past["items"], json!([]));
        let private = outsider(t, q).await?;
        assert_eq!(private["total"], 0);
        assert_eq!(private["hasMore"], false);
        assert_eq!(private["items"], json!([]));
    }
);

reference_test!(
    business_calendar_ties_across_lunch_new_year_and_half_minutes,
    SETUP,
    |t| {
        // Every row has the same one-minute deficit after rounding using the shared calendar.
        t.sql(r#"INSERT INTO tasks(title,task_number,column_id,created_by_id,start_date,due_date,time_norm_minutes,"createdAt","updatedAt")
        SELECT 'Calendar',100+n,1,1,starts::timestamptz,due::timestamptz,norm,now(),now() FROM (VALUES
            (1,'2026-12-31T13:29Z','2027-01-15T05:01Z',3),
            (2,'2026-11-25T09:59Z','2026-11-25T10:31Z',3),
            (3,'2026-11-25T05:00Z','2026-11-25T05:00:30Z',1),
            (4,'2026-11-25T05:02Z','2026-11-25T05:03Z',2)
        ) AS cases(n,starts,due,norm) ORDER BY n"#).await?;
        for direction in ["asc", "desc"] {
            let p = page(
                t,
                &format!("search=Calendar&sortBy=productionDelay&sortDirection={direction}"),
            )
            .await?;
            assert_eq!(task_ids(&p), [4, 5, 6, 7]);
        }
    }
);
