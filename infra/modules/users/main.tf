terraform {
  required_providers {
    aws = {
      source = "hashicorp/aws"
    }
  }
}

variable "table_name" {
  description = "Name of the homeserver table, with string keys pk and sk."
  type        = string
}

variable "users" {
  description = "Managed Matrix accounts, keyed by permanent lowercase localpart. Removing a key disables the account."
  type        = map(object({ display_name = string }))
  validation {
    condition = alltrue([
      for name, user in var.users : can(regex("^[a-z0-9][a-z0-9._=-]{0,63}$", name)) && length(user.display_name) <= 100
    ])
    error_message = "Use lowercase Matrix localparts up to 64 characters and display names up to 100 characters."
  }
}

# An add after removal is an explicit reactivation of the same Matrix identity.
# The new generation prevents old credentials and sessions from becoming valid.
resource "terraform_data" "activation" {
  for_each = var.users
}

resource "aws_dynamodb_table_item" "user" {
  for_each   = var.users
  table_name = var.table_name
  hash_key   = "pk"
  range_key  = "sk"
  item = jsonencode({
    pk           = { S = "roster" }
    sk           = { S = each.key }
    display_name = { S = each.value.display_name }
    activation   = { S = terraform_data.activation[each.key].id }
  })
}
