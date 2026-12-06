from odoo import models, fields


class LambdaCountry(models.Model):
    _name = 'lambda.country'

    code = fields.Char()


class LambdaPartner(models.Model):
    _name = 'lambda.partner'

    country_id = fields.Many2one('lambda.country')


class LambdaOwner(models.Model):
    _name = 'lambda.owner'

    partner_id = fields.Many2one('lambda.partner')


class LambdaChild(models.Model):
    _name = 'lambda.child'

    bom_id = fields.Many2one('lambda.bom')
    section_id = fields.Many2one(
        'lambda.section',
        domain="[('bom_id', '=', bom_id), ('parent_id', '=', False), ('id', '!=', id)]",
    )
    owner_id = fields.Many2one(
        'lambda.owner',
        domain="[('partner_id.country_id', '=', 1), ('partner_id.nope', '=', 1)]",
    )
    raw_id = fields.Many2one('lambda.section', domain=r"[('bom_id', '=', 1)]")
    triple_id = fields.Many2one('lambda.section', domain="""[
        ('bom_id', '=', 1),
    ]""")
    accent_id = fields.Many2one('lambda.section', domain="[('name', '=', 'été'), ('parent_id', '=', 1)]")
    concat_id = fields.Many2one('lambda.section', domain="[('name', '=', 1), "
                                                         "('parent_id', '=', 1)]")
    escape_id = fields.Many2one('lambda.section', domain="[('name', '=', 'a\tb'), ('bom_id', '=', 1)]")
    broken_id = fields.Many2one('lambda.section', domain="[('bom_id', '=', ")
    after_broken_id = fields.Many2one('lambda.section', domain="[('parent_id', '=', 1)]")
    typing_id = fields.Many2one('lambda.section', domain="[('bom_id', '=', 1)]")
