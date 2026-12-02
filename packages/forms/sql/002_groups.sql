-- An anonymous survey's groups (department, location) as an invitation named them. They are kept apart from the response
-- (no entity field, so no list, record, export row, event or audit entry shows them next to one response) and are read only
-- as dimensions of counts, where every cell under the anonymity minimum is withheld (src/withhold.rs).
create table forms_group (
  tenant_id uuid not null,
  form_id uuid not null,
  response_id uuid not null,
  name text not null check (length(name) <= 63),
  value text not null check (length(value) <= 100),
  primary key (tenant_id, response_id, name),
  foreign key (tenant_id, form_id) references e_form (tenant_id, id) on delete cascade,
  foreign key (tenant_id, response_id) references e_form_response (tenant_id, id) on delete cascade
);

alter table forms_group enable row level security;
alter table forms_group force row level security;
create policy tenant_isolation on forms_group using (tenant_id = (select ferrum_tenant()) or (select ferrum_is_system()))
  with check (tenant_id = (select ferrum_tenant()) or (select ferrum_is_system()));
